"""Record deterministic PROFILE SCOPE / secret-identity decisions from the pinned sources.

Source of truth (read with :mod:`ast`, never imported — no service, config,
socket, env or filesystem state is touched):

  * `hermes_cli/profiles.py` — `profiles_to_serve`, `_iter_named_profile_dirs`
  * `hermes_constants.py` — `_PROFILE_IDENTITY_MARKERS`, `_DELETED_PROFILES_DIR`,
    `PROFILE_ID_RE`
  * `tui_gateway/AGENTS.md` § Profile scope + `gateway/runtime_bootstrap_windows.py`
    — "default" is the LAUNCH home; an unscoped secondary read leaks launch creds
  * `hermes_cli/profile_channels.py` — `ChannelKeyIndex.platform_for`,
    `_shared_adapters_active`, the prefix/policy allowlists
  * `hermes_cli/gateway_migrate_guards.py` — `_AUTO_MIGRATION_GUARDS` order

The native core is `rust/hermes_backend/src/gateway_profile_scope.rs`; its byte
replay is `rust/hermes_backend/tests/gateway_profile_scope_parity.rs`; the
freshness guard is `migration/test_gateway_profile_scope_parity.py`.

Run with the pinned test python (stdlib only):
    python migration/gen_gateway_profile_scope_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_PROFILES = _REPO / "hermes_cli" / "profiles.py"
_CONSTANTS = _REPO / "hermes_constants.py"
_CHANNELS = _REPO / "hermes_cli" / "profile_channels.py"
_GUARDS = _REPO / "hermes_cli" / "gateway_migrate_guards.py"
_TUI_AGENTS = _REPO / "tui_gateway" / "AGENTS.md"
_BOOTSTRAP_WINDOWS = _REPO / "gateway" / "runtime_bootstrap_windows.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_profile_scope.json"

MODULE = "gateway_profile_scope"
LAUNCH = "/home/launch"

SERVE_FACT_KEYS = (
    "multiplex",
    "active_profile",
    "launch_home",
    "include_standalone",
    "include_parked",
    "named_dirs",
)
DIR_FACT_KEYS = ("name", "is_dir", "markers", "tombstoned", "standalone", "parked")
RESOLVE_FACT_KEYS = (
    "multiplex_active",
    "requested_profile",
    "launch_home",
    "named_dirs",
    "bound_scope_profile",
    "caller_profile",
    "inherited_profiles",
    "unscoped",
    "requested_key",
    "key_in_scope",
)
CHANNEL_FACT_KEYS = (
    "source_present",
    "platforms",
    "declared_keys",
    "policy_keys",
    "shared_prefixes",
    "explicit_enabled",
    "env_present_keys",
    "credential_sets",
    "env_keys",
)
MIGRATION_FACT_KEYS = (
    "default_home",
    "target_service_kind",
    "default_services",
    "default_uid",
    "default_has_system_unit",
    "standalones",
)
MIGRATION_PROFILE_KEYS = (
    "name",
    "services",
    "uid",
    "has_system_unit",
    "runtime_home",
    "home",
)
BINDING_FIELDS = ("action", "home", "kind")
RESOLVE_FIELDS = ("verdict", "home", "kind", "scope", "key_available")
SERVE_FIELDS = ("entries", "skipped", "count")
CHANNEL_FIELDS = ("kept", "removed", "platforms_configured", "stripped")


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


def _regex_pattern(tree: ast.Module, name: str) -> str:
    node = _assigned_value(tree, name)
    assert isinstance(node, ast.Call), (name, type(node))
    assert isinstance(node.func, ast.Attribute) and node.func.attr == "compile", name
    return ast.literal_eval(node.args[0])


def _function(tree: ast.Module, name: str) -> ast.FunctionDef | ast.AsyncFunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


_CONSTANTS_TREE = _module(_CONSTANTS)
_PROFILES_TREE = _module(_PROFILES)
_CHANNELS_TREE = _module(_CHANNELS)
_GUARDS_TREE = _module(_GUARDS)
_BOOTSTRAP_TREE = _module(_BOOTSTRAP_WINDOWS)

IDENTITY_MARKERS = _literal(_CONSTANTS_TREE, "_PROFILE_IDENTITY_MARKERS")
TOMBSTONE_DIR = _literal(_CONSTANTS_TREE, "_DELETED_PROFILES_DIR")
PROFILE_ID_PATTERN = _regex_pattern(_CONSTANTS_TREE, "PROFILE_ID_RE")

PLATFORM_PREFIX_ALIASES = _literal(_CHANNELS_TREE, "_PLATFORM_ENV_PREFIX_ALIASES")
GATEWAY_POLICY_ID = _literal(_CHANNELS_TREE, "GATEWAY_POLICY_ID")
GATEWAY_POLICY_KEYS = _literal(_CHANNELS_TREE, "_GATEWAY_POLICY_KEYS")
SHARED_WITH_TOOLS = _literal(_CHANNELS_TREE, "_SHARED_WITH_TOOLS")
POLICY_MARKERS = _literal(_CHANNELS_TREE, "_POLICY_MARKERS")
GATEWAY_OWNER_KEYS = _literal(_CHANNELS_TREE, "_GATEWAY_OWNER_KEYS")

_guard_node = _assigned_value(_GUARDS_TREE, "_AUTO_MIGRATION_GUARDS")
assert isinstance(_guard_node, (ast.Tuple, ast.List)), type(_guard_node)
AUTO_MIGRATION_GUARD_ORDER = tuple(
    element.id for element in _guard_node.elts if isinstance(element, ast.Name)
)
ADMINISTRATORS_SID = _literal(_BOOTSTRAP_TREE, "_ADMINISTRATORS_SID")

# The allowlists are load-bearing: a drift in any one of them changes what a
# clone strips or which dir counts as a profile, so refuse to generate silently.
assert IDENTITY_MARKERS == (
    "config.yaml", ".env", "SOUL.md", "profile.yaml", "auth.json", "state.db"
), IDENTITY_MARKERS
assert TOMBSTONE_DIR == ".deleted", TOMBSTONE_DIR
assert PROFILE_ID_PATTERN == r"^[a-z0-9][a-z0-9_-]{0,63}$", PROFILE_ID_PATTERN
assert PLATFORM_PREFIX_ALIASES == {
    "email": ("EMAIL_",),
    "qqbot": ("QQ_",),
    "relay": ("GATEWAY_RELAY_",),
    "sms": ("TWILIO_",),
}, PLATFORM_PREFIX_ALIASES
assert GATEWAY_POLICY_ID == "gateway"
assert GATEWAY_POLICY_KEYS == ("GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS")
assert SHARED_WITH_TOOLS == {"sms": ("TWILIO_",), "email": ("EMAIL_",)}, SHARED_WITH_TOOLS
assert POLICY_MARKERS == (
    "_ALLOWED_USERS", "_ALLOW_ALL_USERS", "_ALLOWED_CHATS", "_HOME_CHANNEL", "_HOME_ADDRESS"
), POLICY_MARKERS
assert GATEWAY_OWNER_KEYS == ("multiplex_profiles", "profile_routes")
assert AUTO_MIGRATION_GUARD_ORDER == (
    "_guard_service_domain", "_guard_unix_user", "_guard_home_tree"
), AUTO_MIGRATION_GUARD_ORDER
assert ADMINISTRATORS_SID == "S-1-5-32-544", ADMINISTRATORS_SID

_serve_fn = _function(_PROFILES_TREE, "profiles_to_serve")
_serve_kwonly = {arg.arg for arg in _serve_fn.args.kwonlyargs}
assert _serve_kwonly == {"include_standalone", "include_parked"}, _serve_kwonly
assert [ast.literal_eval(default) for default in _serve_fn.args.kw_defaults] == [False, False]
_iter_fn = _function(_PROFILES_TREE, "_iter_named_profile_dirs")
assert "live_only" in {arg.arg for arg in _iter_fn.args.kwonlyargs}

_agents_text = " ".join(_TUI_AGENTS.read_text(encoding="utf-8").split())
assert '"default" means the launch home' in _agents_text
assert "policy still come from the launch profile" in _agents_text
assert "credentials and" in _agents_text

_ID_RE = re.compile(PROFILE_ID_PATTERN)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_profile_scope.rs
# --------------------------------------------------------------------------- #

def marker(is_file: bool = False, is_symlink: bool = False) -> dict:
    return {"is_file": is_file, "is_symlink": is_symlink}


def profile_dir(
    name: str,
    marker_name: str | None = None,
    marker_fact: dict | None = None,
    *,
    is_dir: bool = True,
    tombstoned: bool = False,
    standalone: bool = False,
    parked: bool = False,
    markers: dict | None = None,
) -> dict:
    facts = dict(markers or {})
    if marker_name is not None:
        facts[marker_name] = marker_fact or marker(True, False)
    result = {
        "name": name,
        "is_dir": is_dir,
        "markers": facts,
        "tombstoned": tombstoned,
        "standalone": standalone,
        "parked": parked,
    }
    assert tuple(result) == DIR_FACT_KEYS
    return result


def serve_facts(
    multiplex: bool,
    active_profile: str,
    named_dirs: list[dict] | None = None,
    *,
    launch_home: str = LAUNCH,
    include_standalone: bool = False,
    include_parked: bool = False,
) -> dict:
    result = {
        "multiplex": multiplex,
        "active_profile": active_profile,
        "launch_home": launch_home,
        "include_standalone": include_standalone,
        "include_parked": include_parked,
        "named_dirs": list(named_dirs or []),
    }
    assert tuple(result) == SERVE_FACT_KEYS
    return result


def resolve_facts(
    requested_profile: str,
    named_dirs: list[dict] | None = None,
    *,
    multiplex_active: bool = True,
    launch_home: str = LAUNCH,
    bound_scope_profile: str | None = None,
    caller_profile: str | None = None,
    inherited_profiles: list[str] | None = None,
    unscoped: bool = False,
    requested_key: str = "SOME_TOKEN",
    key_in_scope: bool = True,
) -> dict:
    result = {
        "multiplex_active": multiplex_active,
        "requested_profile": requested_profile,
        "launch_home": launch_home,
        "named_dirs": list(named_dirs or []),
        "bound_scope_profile": bound_scope_profile,
        "caller_profile": caller_profile,
        "inherited_profiles": list(inherited_profiles or []),
        "unscoped": unscoped,
        "requested_key": requested_key,
        "key_in_scope": key_in_scope,
    }
    assert tuple(result) == RESOLVE_FACT_KEYS
    return result


def channel_facts(
    env_keys: list[str],
    *,
    source_present: bool = True,
    platforms: list[str] | None = None,
    declared_keys: dict | None = None,
    policy_keys: list[str] | None = None,
    shared_prefixes: dict | None = None,
    explicit_enabled: dict | None = None,
    env_present_keys: list[str] | None = None,
    credential_sets: dict | None = None,
) -> dict:
    result = {
        "source_present": source_present,
        "platforms": list(platforms or []),
        "declared_keys": dict(declared_keys or {}),
        "policy_keys": list(policy_keys or []),
        "shared_prefixes": {k: list(v) for k, v in (shared_prefixes or {}).items()},
        "explicit_enabled": dict(explicit_enabled or {}),
        "env_present_keys": list(env_present_keys or []),
        "credential_sets": {k: list(v) for k, v in (credential_sets or {}).items()},
        "env_keys": list(env_keys),
    }
    assert tuple(result) == CHANNEL_FACT_KEYS
    return result


def migration_profile(
    name: str,
    *,
    services: list[str] | None = None,
    uid: int | None = None,
    has_system_unit: bool = False,
    runtime_home: str | None = None,
    home: str | None = None,
) -> dict:
    result = {
        "name": name,
        "services": list(services or []),
        "uid": uid,
        "has_system_unit": has_system_unit,
        "runtime_home": runtime_home,
        "home": home if home is not None else f"{LAUNCH}/profiles/{name}",
    }
    assert tuple(result) == MIGRATION_PROFILE_KEYS
    return result


def migration_facts(
    standalones: list[dict] | None = None,
    *,
    default_home: str = LAUNCH,
    target_service_kind: str | None = "systemd",
    default_services: list[str] | None = None,
    default_uid: int | None = 0,
    default_has_system_unit: bool = False,
) -> dict:
    result = {
        "default_home": default_home,
        "target_service_kind": target_service_kind,
        "default_services": list(default_services if default_services is not None else ["systemd"]),
        "default_uid": default_uid,
        "default_has_system_unit": default_has_system_unit,
        "standalones": list(standalones or []),
    }
    assert tuple(result) == MIGRATION_FACT_KEYS
    return result


def normalize_profile_name(name: str) -> str | None:
    stripped = name.strip()
    if not stripped:
        return None
    canon = stripped.lower()
    return "default" if canon == "default" else canon


def valid_profile_id(name: str) -> bool:
    return _ID_RE.match(name) is not None


def named_profile_has_identity(dir_fact: dict) -> bool:
    return any(
        dir_fact["markers"].get(marker_name, {}).get("is_file", False)
        or dir_fact["markers"].get(marker_name, {}).get("is_symlink", False)
        for marker_name in IDENTITY_MARKERS
    )


def is_live_named(dir_fact: dict) -> bool:
    return (
        dir_fact["is_dir"]
        and named_profile_has_identity(dir_fact)
        and not dir_fact["tombstoned"]
    )


def find_dir(dirs: list[dict], name: str) -> dict | None:
    return next((entry for entry in dirs if entry["name"] == name), None)


def named_home(launch_home: str, name: str) -> str:
    return f"{launch_home.rstrip('/')}/profiles/{name}"


def serve_mirror(f: dict) -> dict:
    entries: list[dict] = []
    skipped: list[dict] = []
    if not f["multiplex"]:
        raw = f["active_profile"]
        canon = normalize_profile_name(raw)
        if canon is None:
            skipped.append({"name": raw, "reason": "invalid_name"})
        elif canon == "default":
            entries.append({"name": "default", "home": f["launch_home"], "kind": "launch"})
        elif not valid_profile_id(canon):
            skipped.append({"name": canon, "reason": "invalid_name"})
        else:
            found = find_dir(f["named_dirs"], canon)
            if found is not None and found["tombstoned"]:
                skipped.append({"name": canon, "reason": "tombstoned"})
            elif found is not None and is_live_named(found):
                entries.append({
                    "name": canon,
                    "home": named_home(f["launch_home"], canon),
                    "kind": "named",
                })
            else:
                skipped.append({"name": canon, "reason": "unknown_profile"})
    else:
        entries.append({"name": "default", "home": f["launch_home"], "kind": "launch"})
        for entry in sorted(f["named_dirs"], key=lambda item: item["name"]):
            name = entry["name"]
            if not entry["is_dir"]:
                reason = "not_a_directory"
            elif name == "default":
                reason = "reserved_name"
            elif not valid_profile_id(name):
                reason = "invalid_name"
            elif not named_profile_has_identity(entry):
                reason = "no_identity"
            elif entry["tombstoned"]:
                reason = "tombstoned"
            elif not f["include_standalone"] and entry["standalone"]:
                reason = "standalone"
            elif not f["include_parked"] and entry["parked"]:
                reason = "parked"
            else:
                reason = None
            if reason is not None:
                skipped.append({"name": name, "reason": reason})
            else:
                entries.append({
                    "name": name,
                    "home": named_home(f["launch_home"], name),
                    "kind": "named",
                })
    return {"entries": entries, "skipped": skipped, "count": len(entries)}


def binding_mirror(f: dict) -> dict:
    def deny(action: str) -> dict:
        return {"action": action, "home": "", "kind": "none"}

    canon = normalize_profile_name(f["requested_profile"])
    if canon is None:
        return deny("deny_invalid")
    if canon == "default":
        return {"action": "bind_launch", "home": f["launch_home"], "kind": "launch"}
    if not valid_profile_id(canon):
        return deny("deny_invalid")
    found = find_dir(f["named_dirs"], canon)
    if found is None:
        return deny("refuse_unknown")
    if found["tombstoned"]:
        return deny("refuse_tombstoned")
    if not is_live_named(found):
        return deny("refuse_unknown")
    if found["parked"]:
        return deny("refuse_parked")
    if f["multiplex_active"] and f["unscoped"]:
        return deny("deny_unscoped")
    bound = f["bound_scope_profile"]
    if bound is not None:
        caller = f["caller_profile"]
        authorized = bound == canon and (
            caller is None or caller == bound or caller in f["inherited_profiles"]
        )
    else:
        authorized = not f["multiplex_active"]
    if not authorized:
        return deny("deny_cross_profile")
    return {
        "action": "bind_named",
        "home": named_home(f["launch_home"], canon),
        "kind": "named",
    }


_RESOLVE_BY_ACTION = {
    "bind_named": "served",
    "bind_launch": "launch_home",
    "deny_unscoped": "unscoped_denied",
    "deny_cross_profile": "cross_profile_denied",
    "refuse_unknown": "unknown_profile",
    "refuse_tombstoned": "tombstoned",
    "refuse_parked": "parked",
    "deny_invalid": "invalid_name",
}


def resolve_mirror(f: dict) -> dict:
    binding = binding_mirror(f)
    action = binding["action"]
    granted = action in ("bind_named", "bind_launch")
    return {
        "verdict": _RESOLVE_BY_ACTION[action],
        "home": binding["home"],
        "kind": binding["kind"],
        "scope": action,
        "key_available": granted and f["key_in_scope"],
    }


def platform_env_prefixes(platform_id: str) -> list[str]:
    canonical = platform_id.upper().replace("-", "_") + "_"
    return [canonical, *PLATFORM_PREFIX_ALIASES.get(platform_id, ())]


def shared_adapters_active(f: dict) -> set[str]:
    active: set[str] = set()
    if not f["source_present"]:
        return set(f["shared_prefixes"])
    for pid in f["shared_prefixes"]:
        explicit = f["explicit_enabled"].get(pid)
        if explicit is True:
            active.add(pid)
            continue
        if explicit is False:
            continue
        creds = f["credential_sets"].get(pid, [])
        if creds and all(key in f["env_present_keys"] for key in creds):
            active.add(pid)
    return active


def channel_prefix_index(f: dict) -> list[tuple[str, str]]:
    pairs: list[tuple[str, str]] = []
    for pid in f["platforms"]:
        prefixes = platform_env_prefixes(pid)
        for extra in f["shared_prefixes"].get(pid, []):
            if extra not in prefixes:
                prefixes.append(extra)
        for prefix in prefixes:
            pairs.append((prefix, pid))
    pairs.sort(key=lambda item: -len(item[0]))  # stable, longest prefix wins
    return pairs


def is_policy_key(key: str, f: dict) -> bool:
    return key in f["policy_keys"] or any(marker in key for marker in POLICY_MARKERS)


def platform_for(key: str, index: list[tuple[str, str]], f: dict, active: set[str]) -> str | None:
    declared = f["declared_keys"].get(key)
    if declared:
        return declared
    pid = next((owner for prefix, owner in index if key.startswith(prefix)), None)
    if pid is None:
        return None
    shared = f["shared_prefixes"].get(pid)
    if (
        shared
        and key.startswith(tuple(shared))
        and pid not in active
        and not is_policy_key(key, f)
    ):
        return None
    return pid


def channel_strip_mirror(f: dict) -> dict:
    active = shared_adapters_active(f)
    index = channel_prefix_index(f)
    kept: list[str] = []
    removed: list[dict] = []
    configured: set[str] = set()
    for key in f["env_keys"]:
        pid = platform_for(key, index, f, active)
        if pid is None:
            kept.append(key)
        else:
            if pid != GATEWAY_POLICY_ID:
                configured.add(pid)
            removed.append({"key": key, "platform": pid})
    return {
        "kept": kept,
        "removed": removed,
        "platforms_configured": sorted(configured),
        "stripped": bool(removed),
    }


def same_service_set(left: list[str], right: list[str]) -> bool:
    return set(left) == set(right)


def is_relative_to(path: str, root: str) -> bool:
    def parts(value: str) -> list[str]:
        return [segment for segment in re.split(r"[/\\]", value) if segment and segment != "."]

    path_parts, root_parts = parts(path), parts(root)
    return len(path_parts) >= len(root_parts) and path_parts[: len(root_parts)] == root_parts


def base_finding(profile: dict) -> dict:
    return {
        "profile": profile["name"],
        "kind": "",
        "services": [],
        "reference": [],
        "uid": None,
        "default_uid": None,
        "home": "",
        "runtime_home": "",
    }


def guard_service_domain(f: dict, profile: dict) -> dict | None:
    finding = base_finding(profile)
    if len(profile["services"]) > 1:
        finding["kind"] = "ambiguous_service"
        finding["services"] = list(profile["services"])
        return finding
    target = [f["target_service_kind"]] if f["target_service_kind"] is not None else []
    reference = list(f["default_services"]) if f["default_services"] else target
    if same_service_set(profile["services"], reference):
        return None
    finding["kind"] = "service_domain"
    finding["services"] = list(profile["services"])
    finding["reference"] = reference
    return finding


def guard_unix_user(f: dict, profile: dict) -> dict | None:
    finding = base_finding(profile)
    finding["uid"] = profile["uid"]
    finding["default_uid"] = f["default_uid"]
    if f["default_uid"] is None and f["default_has_system_unit"]:
        finding["kind"] = "default_unresolved_principal"
        return finding
    if profile["uid"] is None and profile["has_system_unit"]:
        finding["kind"] = "unresolved_principal"
        return finding
    if (
        profile["uid"] is not None
        and f["default_uid"] is not None
        and profile["uid"] != f["default_uid"]
    ):
        finding["kind"] = "privilege_boundary"
        return finding
    return None


def guard_home_tree(f: dict, profile: dict) -> dict | None:
    profiles_root = f"{f['default_home'].rstrip('/')}/profiles"
    runtime = profile["runtime_home"] if profile["runtime_home"] is not None else profile["home"]
    if is_relative_to(runtime, profiles_root):
        return None
    finding = base_finding(profile)
    finding["kind"] = "home_tree"
    finding["home"] = profile["home"]
    finding["runtime_home"] = runtime
    return finding


_MIGRATION_GUARDS = (guard_service_domain, guard_unix_user, guard_home_tree)
assert tuple(guard.__name__[6:] for guard in _MIGRATION_GUARDS) == (
    "service_domain", "unix_user", "home_tree"
)


def migration_blockers_mirror(f: dict) -> dict:
    findings: list[dict] = []
    for profile in f["standalones"]:
        for guard in _MIGRATION_GUARDS:
            finding = guard(f, profile)
            if finding is not None and finding not in findings:
                findings.append(finding)
    return {"findings": findings}


# --------------------------------------------------------------------------- #
# Recorded cases
# --------------------------------------------------------------------------- #

def _serve_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = serve_mirror(f)
        assert tuple(expected) == SERVE_FIELDS
        recorded.append({"name": name, "input": f, "expected": expected})

    add("single_active_default", serve_facts(False, "default"))
    add(
        "single_active_named_live",
        serve_facts(False, "coder", [profile_dir("coder", "config.yaml")]),
    )
    add(
        "single_active_tombstoned_refused",
        serve_facts(False, "Coder", [profile_dir("coder", ".env", tombstoned=True)]),
    )
    add("multiplex_default_only", serve_facts(True, "default"))
    add(
        "multiplex_live_and_ghost_dirs",
        serve_facts(True, "default", [
            profile_dir("zoe", "SOUL.md"),
            profile_dir("bob", ".env", marker(False, True)),
            profile_dir("ghost", ".env", marker(False, False)),
            profile_dir("dead", "auth.json", tombstoned=True),
            profile_dir("default", "state.db"),
            profile_dir("UPPER", "profile.yaml"),
            profile_dir(".staging-coder", "config.yaml"),
            profile_dir("cron", ".env", is_dir=False),
        ]),
    )
    add(
        "multiplex_dangling_symlink_counts",
        serve_facts(True, "default", [profile_dir("clone", ".env", marker(False, True))]),
    )
    add(
        "multiplex_skips_standalone_and_parked",
        serve_facts(True, "default", [
            profile_dir("solo", "config.yaml", standalone=True),
            profile_dir("parked1", "state.db", parked=True),
            profile_dir("live", "config.yaml"),
        ]),
    )
    add(
        "multiplex_include_flags_enumerate",
        serve_facts(True, "default", [
            profile_dir("solo", "config.yaml", standalone=True),
            profile_dir("parked1", "state.db", parked=True),
        ], include_standalone=True, include_parked=True),
    )
    return recorded


def _resolve_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        binding = binding_mirror(f)
        verdict = resolve_mirror(f)
        assert tuple(binding) == BINDING_FIELDS, name
        assert tuple(verdict) == RESOLVE_FIELDS, name
        recorded.append({
            "name": name,
            "input": f,
            "expected": {"binding": binding, "verdict": verdict},
        })

    live = [profile_dir("alice", ".env")]
    add("default_is_launch_home_unscoped", resolve_facts(" Default ", unscoped=True))
    add(
        "named_bound_key_hit",
        resolve_facts("alice", live, bound_scope_profile="alice", caller_profile="alice"),
    )
    add("named_unscoped_denied", resolve_facts("alice", live, unscoped=True))
    add(
        "foreign_bound_scope_denied",
        resolve_facts("alice", live, bound_scope_profile="bob", caller_profile="alice"),
    )
    add("unknown_profile", resolve_facts("ghost", live, bound_scope_profile="ghost"))
    add(
        "tombstoned_profile",
        resolve_facts("alice", [profile_dir("alice", ".env", tombstoned=True)],
                      bound_scope_profile="alice"),
    )
    add(
        "parked_profile",
        resolve_facts("alice", [profile_dir("alice", ".env", parked=True)],
                      bound_scope_profile="alice"),
    )
    add("invalid_name_refused", resolve_facts("../etc", bound_scope_profile="default"))
    add(
        "single_profile_unscoped_own_env",
        resolve_facts("alice", live, multiplex_active=False, unscoped=True),
    )
    add(
        "inherited_child_scope",
        resolve_facts("alice", live, bound_scope_profile="alice",
                      caller_profile="alice", inherited_profiles=["alice"]),
    )
    add(
        "markerless_dir_refused",
        resolve_facts("shell", [profile_dir("shell", ".env", marker(False, False))],
                      bound_scope_profile="shell"),
    )
    return recorded


def _channel_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = channel_strip_mirror(f)
        assert tuple(expected) == CHANNEL_FIELDS, name
        recorded.append({"name": name, "input": f, "expected": expected})

    sms_shared = {"sms": ["TWILIO_"]}
    sms_creds = {"sms": ["TWILIO_ACCOUNT_SID", "TWILIO_AUTH_TOKEN"]}
    add(
        "canonical_prefix_stripped",
        channel_facts(
            ["TELEGRAM_BOT_TOKEN", "OPENAI_API_KEY", "SOME_FLAG=1"],
            platforms=["telegram"],
        ),
    )
    add(
        "shared_tool_key_kept_when_adapter_inactive",
        channel_facts(["TWILIO_ACCOUNT_SID"], platforms=["sms", "telegram"],
                      shared_prefixes=sms_shared, credential_sets=sms_creds),
    )
    add(
        "shared_tool_key_stripped_when_explicitly_enabled",
        channel_facts(["TWILIO_ACCOUNT_SID"], platforms=["sms", "telegram"],
                      shared_prefixes=sms_shared, explicit_enabled={"sms": True}),
    )
    add(
        "shared_tool_key_stripped_by_complete_credentials",
        channel_facts(["TWILIO_ACCOUNT_SID"], platforms=["sms", "telegram"],
                      shared_prefixes=sms_shared, credential_sets=sms_creds,
                      env_present_keys=["TWILIO_ACCOUNT_SID", "TWILIO_AUTH_TOKEN"]),
    )
    add(
        "explicit_disable_beats_credentials",
        channel_facts(["TWILIO_ACCOUNT_SID"], platforms=["sms", "telegram"],
                      shared_prefixes=sms_shared, explicit_enabled={"sms": False},
                      credential_sets=sms_creds,
                      env_present_keys=["TWILIO_ACCOUNT_SID", "TWILIO_AUTH_TOKEN"]),
    )
    add(
        "policy_marker_stripped_even_for_inactive_shared_prefix",
        channel_facts(["EMAIL_ALLOWED_USERS"], platforms=["sms", "email"],
                      shared_prefixes={"email": ["EMAIL_"]}),
    )
    add(
        "declared_key_beats_prefix",
        channel_facts(["CUSTOM_BOT_TOKEN"], platforms=["telegram"],
                      declared_keys={"CUSTOM_BOT_TOKEN": "telegram"}),
    )
    add(
        "longest_shared_prefix_wins",
        channel_facts(["QQ_TOKEN_SECRET", "QQ_BOT_TOKEN"], platforms=["qqbot", "email"],
                      shared_prefixes={"email": ["QQ_TOKEN_"]},
                      explicit_enabled={"email": True}),
    )
    add(
        "gateway_policy_and_relay_alias",
        channel_facts(["GATEWAY_ALLOWED_USERS", "GATEWAY_RELAY_TOKEN", "QQ_SECRET"],
                      platforms=["relay", "qqbot"],
                      declared_keys={key: GATEWAY_POLICY_ID for key in GATEWAY_POLICY_KEYS},
                      policy_keys=list(GATEWAY_POLICY_KEYS)),
    )
    add(
        "no_source_history_strips_all_shared",
        channel_facts(["TWILIO_ACCOUNT_SID"], source_present=False,
                      platforms=["sms"], shared_prefixes=sms_shared),
    )
    add(
        "config_shaped_owner_keys_are_not_env_channel_keys",
        channel_facts(list(GATEWAY_OWNER_KEYS), platforms=["telegram"]),
    )
    return recorded


def _migration_cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = migration_blockers_mirror(f)
        recorded.append({"name": name, "input": f, "expected": expected})

    add("clean_same_domain_fleet", migration_facts([
        migration_profile("alice", services=["systemd"], uid=0),
    ]))
    add(
        "ambiguous_service_topology",
        migration_facts([
            migration_profile("alice", services=["systemd", "launchd"], uid=0),
        ]),
    )
    add(
        "different_service_domain",
        migration_facts([
            migration_profile("alice", services=["launchd"], uid=0),
        ]),
    )
    add(
        "unix_privilege_boundary",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=1000),
        ]),
    )
    add(
        "unresolved_default_principal",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=1000),
            migration_profile("bob", services=["systemd"], uid=1000),
        ], default_uid=None, default_has_system_unit=True),
    )
    add(
        "unresolved_secondary_principal",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=None, has_system_unit=True),
        ]),
    )
    add(
        "home_outside_profiles_tree",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=0,
                              runtime_home="/srv/other"),
        ]),
    )
    add(
        "repeated_finding_deduped",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=1000),
            migration_profile("alice", services=["systemd"], uid=1000),
        ]),
    )
    add(
        "distinct_profiles_are_not_deduped",
        migration_facts([
            migration_profile("alice", services=["systemd"], uid=1000),
            migration_profile("bob", services=["systemd"], uid=1000),
        ]),
    )
    return recorded


def build() -> dict:
    return {
        "schema": {
            "module": MODULE,
            "launch_profile": "default",
            "launch_home_note": '"default" is the launch home, never ~/.hermes',
            "identity_markers": list(IDENTITY_MARKERS),
            "tombstone_dir": TOMBSTONE_DIR,
            "profile_id_pattern": PROFILE_ID_PATTERN,
            "gateway_policy_id": GATEWAY_POLICY_ID,
            "gateway_policy_keys": list(GATEWAY_POLICY_KEYS),
            "platform_prefix_aliases": {k: list(v) for k, v in PLATFORM_PREFIX_ALIASES.items()},
            "shared_with_tools": {k: list(v) for k, v in SHARED_WITH_TOOLS.items()},
            "policy_markers": list(POLICY_MARKERS),
            "gateway_owner_keys": list(GATEWAY_OWNER_KEYS),
            "auto_migration_guard_order": list(AUTO_MIGRATION_GUARD_ORDER),
            "administrators_sid": ADMINISTRATORS_SID,
            "fact_keys": {
                "serve": list(SERVE_FACT_KEYS),
                "resolve": list(RESOLVE_FACT_KEYS),
                "channel": list(CHANNEL_FACT_KEYS),
                "migration": list(MIGRATION_FACT_KEYS),
            },
            "verdict_fields": {
                "serve": list(SERVE_FIELDS),
                "binding": list(BINDING_FIELDS),
                "resolve": list(RESOLVE_FIELDS),
                "channel": list(CHANNEL_FIELDS),
            },
            "note": "Pure decisions; injected facts only, no env/clock/fs/store/socket.",
        },
        "serve_cases": _serve_cases(),
        "resolve_cases": _resolve_cases(),
        "channel_cases": _channel_cases(),
        "migration_cases": _migration_cases(),
    }


def main() -> None:
    doc = build()
    OUT.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    count = sum(len(doc[key]) for key in (
        "serve_cases", "resolve_cases", "channel_cases", "migration_cases"
    ))
    print(f"wrote {OUT} ({count} cases)")


if __name__ == "__main__":
    main()
