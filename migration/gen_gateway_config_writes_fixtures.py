"""Record deterministic **config-write + migration** pure decisions for the Rust gateway.

This is a decision core, not a config reader/writer. Every decision below is a verbatim mirror of
real Python fact-derivations, read with :mod:`ast` from the pinned sources (no import, no service,
no clock, filesystem, config, DB, socket or thread is touched):

* ``hermes_cli/config.py`` — ``_omitted_config_paths`` + ``_write_config_state`` (additive vs full
  replace, fail-closed deletion guard), ``require_readable_config_before_write`` (unreadable-file
  guard), ``_split_key_path`` / ``_greedy_literal_match`` / ``_phantom_sibling`` / ``_set_nested`` /
  ``_unset_nested`` (dotted set/unset validation), ``_is_env_config_key`` / ``_is_secret_config_key`` /
  ``_ENV_CONFIG_KEYS`` (secret-name routing).
* ``hermes_cli/config_read_errors.py`` — ``_refuse_failed_read`` / ``_refuse_overwrite`` /
  ``FailedConfigRead`` / ``_FIX_PERMS`` / ``_FIX_YAML`` (the fail-closed write guard).
* ``utils/files.py`` — ``atomic_roundtrip_yaml_update`` / ``atomic_roundtrip_yaml_save`` (the
  comment-preserving round-trip writer seam, keyed set/unset and document replace).
* ``hermes_cli/config_env_routing.py`` — ``is_env_setting_key`` / ``_ENV_SHAPE_RE`` (bare
  ``UPPER_SNAKE`` names go to ``.env``, whether registered or not).
* ``hermes_cli/config_credential_values.py`` — ``_is_mask_write_back`` (never persist a redacted
  display mask as a credential, #42727).
* ``hermes_cli/config_defaults.py`` — ``DEFAULT_CONFIG["_config_version"]`` (latest schema version).
* ``hermes_cli/config_migrations.py`` — ``MIGRATIONS`` / ``run_migrations`` /
  ``SUPPORT_FLOOR_VERSION`` / ``LEGACY_KEY_STEPS`` / ``STAMP_INDEPENDENT_STEPS`` (version-gated
  ascending ladder, stop-at-first-failure and stamp computation).
* ``hermes_cli/config_backend.py`` — ``_route`` / ``get_config_backend`` / ``CONFIG_FILENAME`` /
  ``BACKEND_ENV`` (profile scope of the write target; fail-closed on an unavailable backend).

The existing ``rust/hermes_contracts/src/config_keys.rs`` contract is **read** (its entries are
counted and checked for uniqueness) but never duplicated here.

Field lists and constants are read with :mod:`ast` from those real sources; import-time assertions
fail fixture generation on drift. Case inputs are injected facts; ``expected`` values are the
mirrors' results. Rust replay: ``rust/hermes_backend/tests/gateway_config_writes_parity.rs``;
Python freshness guard: ``migration/test_gateway_config_writes_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_config_writes_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CONFIG = _REPO / "hermes_cli" / "config.py"
_READ_ERRORS = _REPO / "hermes_cli" / "config_read_errors.py"
_FILES = _REPO / "utils" / "files.py"
_ENV_ROUTING = _REPO / "hermes_cli" / "config_env_routing.py"
_CREDENTIAL_VALUES = _REPO / "hermes_cli" / "config_credential_values.py"
_DEFAULTS = _REPO / "hermes_cli" / "config_defaults.py"
_MIGRATIONS_FILE = _REPO / "hermes_cli" / "config_migrations.py"
_BACKEND = _REPO / "hermes_cli" / "config_backend.py"
_CONTRACT = _REPO / "rust" / "hermes_contracts" / "src" / "config_keys.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_config_writes.json"

KINDS = (
    "write_mode", "read_guard", "dotted_path", "env_route", "migration", "profile_scope",
)

# --------------------------------------------------------------------------- #
# Hard-coded mirrors, asserted against the real source at import time
# --------------------------------------------------------------------------- #

OMISSION_SHOW_LIMIT = 12
SUPPORT_FLOOR_VERSION = 12
ENV_SHAPE_RE = r"^[A-Z][A-Z0-9_]*$"
CONFIG_FILENAME = "config.yaml"
BACKEND_ENV = "HERMES_CONFIG_BACKEND"
BACKEND_KIND_RE = r"[a-z][a-z0-9_]{0,63}"
KNOWN_BACKENDS = ("file", "remote")

SECRET_CONFIG_KEYS = (
    "api_key", "apikey", "key", "token", "access_token", "refresh_token", "id_token", "secret",
    "client_secret", "password", "passwd", "authorization", "private_key", "bearer", "jwt",
)
SECRET_CONFIG_KEY_SUFFIXES = ("_api_key", "_token", "_secret", "_password", "_key", "_access_key")
NON_SECRET_KEY_SUFFIXES = ("_url", "_host", "_user", "_id", "_domain", "_scheme")
ENV_CONFIG_KEY_SUFFIXES = ("_API_KEY", "_TOKEN", "_SECRET")
ENV_CONFIG_KEY_PREFIX = "TERMINAL_SSH"
ENV_CONFIG_KEYS = (
    "OPENROUTER_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "VOICE_TOOLS_OPENAI_KEY",
    "EXA_API_KEY", "PARALLEL_API_KEY", "FIRECRAWL_API_KEY", "FIRECRAWL_API_URL",
    "FIRECRAWL_GATEWAY_URL", "TOOL_GATEWAY_URL", "CONNECTOR_GATEWAY_URL", "TOOL_GATEWAY_DOMAIN",
    "TOOL_GATEWAY_SCHEME", "TOOL_GATEWAY_USER_TOKEN", "TAVILY_API_KEY", "PERPLEXITY_API_KEY",
    "API_SERVER_KEY", "BROWSERBASE_API_KEY", "BROWSERBASE_PROJECT_ID", "BROWSER_USE_API_KEY",
    "FAL_KEY", "TELEGRAM_BOT_TOKEN", "DISCORD_BOT_TOKEN", "TERMINAL_SSH_HOST",
    "TERMINAL_SSH_USER", "TERMINAL_SSH_KEY", "SUDO_PASSWORD", "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN", "GITHUB_TOKEN",
)
MIGRATION_STEPS = (
    12, 13, 14, 16, 17, 21, 23, 25, 29, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43,
    44, 45, 46, 47, 48, 49, 50, 51, 52, 53,
)
LEGACY_KEY_STEPS = frozenset({12, 14, 16, 17, 29, 33, 38, 39, 42, 43, 46, 50, 51, 52})
STAMP_INDEPENDENT_STEPS = frozenset({46, 50})

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `ConfigWriteFacts` (serde default) exposes the same set.
FACT_KEYS: tuple[str, ...] = (
    "wm_existing", "wm_proposed", "wm_allow_omissions", "wm_creating",
    "gr_state", "gr_root_type", "gr_worker_snapshot", "gr_failed_kind", "gr_permission_error",
    "dp_doc", "dp_path", "dp_set", "dp_via", "dp_value",
    "er_key", "er_registered", "er_meta_password", "er_password_name", "er_value_is_mask",
    "er_value_is_marker", "er_mask_matches_stored",
    "mg_current_ver", "mg_latest_ver", "mg_explicit_version", "mg_failing_steps",
    "mg_stop_at_failure",
    "ps_path", "ps_backend_kind", "ps_backend_available",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "write_mode": (
        "kind", "mode", "primitive", "refused", "refusal", "omitted_paths", "shown",
        "extra_content_appended", "proceed",
    ),
    "read_guard": ("kind", "proceed", "source", "refusal", "fix_hint"),
    "dotted_path": (
        "kind", "valid", "refusal", "segments", "leaf_key", "greedy_hops", "created_mappings",
        "changed", "removed", "shadowed",
    ),
    "env_route": (
        "kind", "destination", "reason", "refusal", "env_name", "credential_name",
        "drop_yaml_copy",
    ),
    "migration": (
        "kind", "floor_refused", "newer_stamp", "warnings", "steps_run", "failed_step",
        "stamp_to", "persist_stamp",
    ),
    "profile_scope": (
        "kind", "is_user_layer", "backend_used", "home", "destination_kind", "profile_scoped",
        "refusal",
    ),
}

# --------------------------------------------------------------------------- #
# Read real shapes / constants (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assign_literal(path: Path, name: str) -> Any:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return ast.literal_eval(value)
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _frozenset_literal(path: Path, name: str) -> frozenset:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            call = value
            if (
                isinstance(call, ast.Call) and isinstance(call.func, ast.Name)
                and call.func.id == "frozenset" and call.args
            ):
                return frozenset(ast.literal_eval(call.args[0]))
    raise AssertionError(f"{path.name}: frozenset assignment {name} not found")


def _regex_pattern(path: Path, name: str) -> str:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            call = value
            if isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute):
                if call.func.attr == "compile" and call.args:
                    return ast.literal_eval(call.args[0])
    raise AssertionError(f"{path.name}: regex assignment {name} not found")


def _fn_string_literals(path: Path, fn_name: str) -> list[str]:
    for node in _tree(path).body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == fn_name:
            return [
                sub.value for sub in ast.walk(node)
                if isinstance(sub, ast.Constant) and isinstance(sub.value, str)
            ]
    raise AssertionError(f"{path.name}: function {fn_name} not found")


def _numeric(expr: ast.expr) -> Any:
    """Evaluate a constant numeric expression (literals and ``+ - * /``) without importing."""
    if isinstance(expr, ast.Constant) and isinstance(expr.value, (int, float)):
        return expr.value
    if isinstance(expr, ast.UnaryOp) and isinstance(expr.op, ast.USub):
        return -_numeric(expr.operand)
    if isinstance(expr, ast.BinOp):
        left, right = _numeric(expr.left), _numeric(expr.right)
        if isinstance(expr.op, ast.Mult):
            return left * right
        if isinstance(expr.op, ast.Add):
            return left + right
        if isinstance(expr.op, ast.Sub):
            return left - right
        if isinstance(expr.op, ast.Div):
            return left / right
    raise AssertionError(f"unsupported numeric expression: {ast.dump(expr)}")


def _default_config_value(name: str) -> Any:
    """Read one top-level ``DEFAULT_CONFIG`` entry without literal-evaluating the whole dict."""
    for node in _tree(_DEFAULTS).body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == "DEFAULT_CONFIG" for t in node.targets
        ):
            assert isinstance(node.value, ast.Dict)
            for key, value in zip(node.value.keys, node.value.values):
                if isinstance(key, ast.Constant) and key.value == name:
                    if isinstance(value, ast.Constant):
                        return value.value
                    return _numeric(value)
    raise AssertionError(f"config_defaults.py: DEFAULT_CONFIG[{name!r}] not found")


def _migration_steps() -> tuple[int, ...]:
    for node in _tree(_MIGRATIONS_FILE).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is None:
            continue
        if any(isinstance(t, ast.Name) and t.id == "MIGRATIONS" for t in targets):
            assert isinstance(value, ast.Tuple)
            return tuple(
                ast.literal_eval(elt.elts[0])
                for elt in value.elts
                if isinstance(elt, ast.Tuple) and elt.elts
            )
    raise AssertionError("config_migrations.py: MIGRATIONS not found")


def _omission_show_limit() -> int:
    source = _CONFIG.read_text(encoding="utf-8")
    match = re.search(r"omitted\[:(\d+)\]", source)
    assert match is not None
    assert re.search(rf"len\(omitted\) > {match.group(1)}", source) is not None
    return int(match.group(1))


def _config_keys_contract_entries() -> int:
    text = _CONTRACT.read_text(encoding="utf-8")
    names = re.findall(r'\(\s*"([^"]+)",\s*"[^"]+"\s*\)', text)
    assert names, "config_keys.rs contract is empty"
    assert len(names) == len(set(names)), "config_keys.rs contract has duplicate keys"
    assert names == sorted(names), "config_keys.rs contract is not sorted"
    return len(names)


# Import-time drift assertions: mirrors must equal the real pinned source.
assert _omission_show_limit() == OMISSION_SHOW_LIMIT
assert _assign_literal(_MIGRATIONS_FILE, "SUPPORT_FLOOR_VERSION") == SUPPORT_FLOOR_VERSION
assert _default_config_value("_config_version") == MIGRATION_STEPS[-1] == 53
assert _assign_literal(_BACKEND, "CONFIG_FILENAME") == CONFIG_FILENAME
assert _assign_literal(_BACKEND, "BACKEND_ENV") == BACKEND_ENV
assert _regex_pattern(_BACKEND, "_KIND_RE") == BACKEND_KIND_RE
assert any("file" in text and "remote" in text for text in _fn_string_literals(_BACKEND, "_backend_for"))
assert _regex_pattern(_ENV_ROUTING, "_ENV_SHAPE_RE") == ENV_SHAPE_RE
assert _frozenset_literal(_CONFIG, "_SECRET_CONFIG_KEYS") == frozenset(SECRET_CONFIG_KEYS)
assert _assign_literal(_CONFIG, "_SECRET_CONFIG_KEY_SUFFIXES") == SECRET_CONFIG_KEY_SUFFIXES
assert _assign_literal(_CONFIG, "_NON_SECRET_KEY_SUFFIXES") == NON_SECRET_KEY_SUFFIXES
assert _frozenset_literal(_CONFIG, "_ENV_CONFIG_KEYS") == frozenset(ENV_CONFIG_KEYS)
_is_env_literals = _fn_string_literals(_CONFIG, "_is_env_config_key")
assert all(suffix in _is_env_literals for suffix in ENV_CONFIG_KEY_SUFFIXES)
assert ENV_CONFIG_KEY_PREFIX in _is_env_literals
assert _migration_steps() == MIGRATION_STEPS
assert _frozenset_literal(_MIGRATIONS_FILE, "LEGACY_KEY_STEPS") == LEGACY_KEY_STEPS
assert _frozenset_literal(_MIGRATIONS_FILE, "STAMP_INDEPENDENT_STEPS") == STAMP_INDEPENDENT_STEPS
assert _assign_literal(_READ_ERRORS, "_FIX_PERMS") == "Fix the file permissions or move it aside first."
assert "{backups}" in _assign_literal(_READ_ERRORS, "_FIX_YAML")
assert "def atomic_roundtrip_yaml_update" in _FILES.read_text(encoding="utf-8")
assert "def atomic_roundtrip_yaml_save" in _FILES.read_text(encoding="utf-8")
assert "def _write_config_state" in _CONFIG.read_text(encoding="utf-8")
assert "def write_changes" in _BACKEND.read_text(encoding="utf-8")
assert "class ConfigBackendUnavailable" in _BACKEND.read_text(encoding="utf-8")
assert len(FACT_KEYS) == 29 and len(set(FACT_KEYS)) == len(FACT_KEYS)
assert set(FACT_KEYS) == {
    "wm_existing", "wm_proposed", "wm_allow_omissions", "wm_creating",
    "gr_state", "gr_root_type", "gr_worker_snapshot", "gr_failed_kind", "gr_permission_error",
    "dp_doc", "dp_path", "dp_set", "dp_via", "dp_value",
    "er_key", "er_registered", "er_meta_password", "er_password_name", "er_value_is_mask",
    "er_value_is_marker", "er_mask_matches_stored",
    "mg_current_ver", "mg_latest_ver", "mg_explicit_version", "mg_failing_steps",
    "mg_stop_at_failure", "ps_path", "ps_backend_kind", "ps_backend_available",
}
LATEST_CONFIG_VERSION = _default_config_value("_config_version")

_ENV_SHAPE = re.compile(ENV_SHAPE_RE)


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected; no secret value is ever echoed)
# --------------------------------------------------------------------------- #

def _omitted(existing: dict, proposed: dict, prefix: tuple[str, ...] = ()) -> list[str]:
    """``config.py::_omitted_config_paths`` — recursive, insertion-ordered."""
    out: list[str] = []
    for key, old in existing.items():
        path = prefix + (str(key),)
        if key not in proposed:
            out.append(".".join(path))
            continue
        new = proposed[key]
        if isinstance(old, dict):
            if isinstance(new, dict):
                out.extend(_omitted(old, new, path))
            elif old:
                out.append(".".join(path))
    return out


def _shown(omitted: list[str]) -> str:
    shown = ", ".join(omitted[:OMISSION_SHOW_LIMIT])
    if len(omitted) > OMISSION_SHOW_LIMIT:
        shown += f", +{len(omitted) - OMISSION_SHOW_LIMIT} more"
    return shown


def _write_mode(f: dict) -> dict:
    omitted = _omitted(f["wm_existing"], f["wm_proposed"])
    refused = not f["wm_allow_omissions"] and bool(omitted)
    return {
        "kind": "write_mode",
        "mode": "replace" if f["wm_allow_omissions"] else "additive",
        "primitive": "atomic_roundtrip_yaml_save",
        "refused": refused,
        "refusal": "omitted_paths" if refused else "",
        "omitted_paths": omitted,
        "shown": _shown(omitted),
        "extra_content_appended": f["wm_creating"],
        "proceed": not refused,
    }


def _read_guard(f: dict) -> dict:
    def out(proceed: bool, source: str, refusal: str, fix_hint: str) -> dict:
        return {
            "kind": "read_guard", "proceed": proceed, "source": source,
            "refusal": refusal, "fix_hint": fix_hint,
        }

    if f["gr_worker_snapshot"]:
        return out(True, "snapshot", "", "")
    state = f["gr_state"]
    if state == "missing":
        return out(True, "missing", "", "")
    if state == "empty":
        return out(True, "empty", "", "")
    if state == "mapping":
        return out(True, "mapping", "", "")
    if state == "unreadable_stat":
        return out(False, "unreadable_stat", "cannot be accessed", "perms")
    if state == "unreadable_read":
        return out(False, "unreadable_read", "cannot be read", "perms")
    if state == "parse_error":
        return out(False, "parse_error", "has a formatting error", "yaml")
    if state == "non_mapping":
        return out(
            False, "non_mapping",
            f"must start with settings names, but its top level is a {f['gr_root_type']}",
            "yaml",
        )
    if state == "failed_read":
        kind = f["gr_failed_kind"]
        if kind == "oserror":
            return out(
                False, "failed_read", "could not be read",
                "perms" if f["gr_permission_error"] else "retry",
            )
        if kind == "system_exit":
            return out(False, "failed_read", "backend_unavailable", "")
        return out(False, "failed_read", "has a formatting error", "yaml")
    return out(False, state, "unknown_config_state", "")


def _split_key_path(key: str) -> list[str]:
    """``config.py::_split_key_path`` — escape-aware split."""
    parts: list[str] = []
    current: list[str] = []
    i = 0
    while i < len(key):
        if key[i] == "\\" and key[i + 1:i + 2] == ".":
            current.append(".")
            i += 2
            continue
        if key[i] == ".":
            parts.append("".join(current))
            current = []
        else:
            current.append(key[i])
        i += 1
    parts.append("".join(current))
    return parts


def _greedy(container: Any, parts: list[str]) -> tuple[str, int] | None:
    if not isinstance(container, dict) or not parts:
        return None
    for n in range(len(parts), 0, -1):
        candidate = ".".join(parts[:n])
        if candidate in container:
            return candidate, n
    return None


def _phantom(container: Any, part: str) -> str | None:
    if not isinstance(container, dict):
        return None
    prefix = part + "."
    return next((k for k in container if isinstance(k, str) and k.startswith(prefix)), None)


def _cli_set_sim(current: Any, parts: list[str], i: int, value: Any, sim: dict) -> str:
    """``config.py::_set_nested`` simulation; returns a refusal code or ''."""
    if i >= len(parts):
        return ""
    remaining = parts[i:]
    at_leaf = len(remaining) == 1
    if isinstance(current, list):
        part = remaining[0]
        try:
            idx = int(part)
        except (TypeError, ValueError):
            return "non_numeric_list_index"
        if idx >= len(current):
            return "list_index_out_of_range"
        if at_leaf:
            current[idx] = value
            sim["leaf_key"] = part
            sim["changed"] = True
            return ""
        return _cli_set_sim(current[idx], parts, i + 1, value, sim)
    if isinstance(current, dict):
        match = _greedy(current, remaining)
        if match is not None:
            key, consumed = match
            if consumed > 1:
                sim["greedy_hops"] += 1
            if i + consumed == len(parts):
                sim["leaf_key"] = key
                sim["changed"] = True
                current[key] = value
                return ""
            child = current[key]
            if not isinstance(child, (dict, list)):
                current[key] = {}
                sim["created_mappings"].append(key)
                child = current[key]
            return _cli_set_sim(child, parts, i + consumed, value, sim)
        part = remaining[0]
        if at_leaf:
            sim["leaf_key"] = part
            sim["changed"] = True
            current[part] = value
            return ""
        shadowed = _phantom(current, part)
        if shadowed is not None:
            sim["shadowed"] = shadowed
            return "phantom_sibling"
        if part not in current:
            current[part] = {}
            sim["created_mappings"].append(part)
        return _cli_set_sim(current[part], parts, i + 1, value, sim)
    return "navigate_into_scalar"


def _cli_unset_sim(current: Any, parts: list[str], i: int, sim: dict) -> None:
    """``config.py::_unset_nested`` / ``_locate_nested`` simulation (plain False on a miss)."""
    if i >= len(parts):
        return
    remaining = parts[i:]
    if isinstance(current, list):
        try:
            idx = int(remaining[0])
        except (TypeError, ValueError):
            return
        if idx >= len(current):
            return
        if i + 1 == len(parts):
            sim["leaf_key"] = remaining[0]
            sim["removed"] = True
            sim["changed"] = True
        else:
            _cli_unset_sim(current[idx], parts, i + 1, sim)
        return
    if isinstance(current, dict):
        match = _greedy(current, remaining)
        if match is None:
            return
        key, consumed = match
        if consumed > 1:
            sim["greedy_hops"] += 1
        if i + consumed == len(parts):
            sim["leaf_key"] = key
            sim["removed"] = key in current
            sim["changed"] = sim["removed"]
        elif key in current:
            _cli_unset_sim(current[key], parts, i + consumed, sim)


def _keyed_sim(current: Any, parts: list[str], i: int, set_: bool, value: Any, sim: dict) -> None:
    """``utils.files.atomic_roundtrip_yaml_update`` simulation (keyed writer seam)."""
    if i >= len(parts):
        return
    remaining = parts[i:]
    match = _greedy(current, remaining)
    seg, consumed = match if match is not None else (remaining[0], 1)
    if consumed > 1:
        sim["greedy_hops"] += 1
    if i + consumed == len(parts):
        sim["leaf_key"] = seg
        if isinstance(current, dict):
            if set_:
                sim["changed"] = True
                current[seg] = value
            else:
                sim["removed"] = seg in current
                if sim["removed"]:
                    del current[seg]
                sim["changed"] = sim["removed"]
        return
    is_map = isinstance(current, dict) and seg in current and isinstance(current.get(seg), dict)
    if not is_map:
        if not set_:
            return  # None under a missing/scalar parent: nothing to remove
        if isinstance(current, dict):
            current[seg] = {}
            sim["created_mappings"].append(seg)
    if isinstance(current, dict) and seg in current:
        _keyed_sim(current[seg], parts, i + consumed, set_, value, sim)


def _dotted_path(f: dict) -> dict:
    parts = _split_key_path(f["dp_path"])
    doc = copy.deepcopy(f["dp_doc"])
    if not isinstance(doc, dict):
        doc = {}
    sim: dict[str, Any] = {
        "leaf_key": "", "greedy_hops": 0, "created_mappings": [], "changed": False,
        "removed": False, "shadowed": "",
    }
    refusal = ""
    if f["dp_via"] == "cli":
        if f["dp_set"]:
            refusal = _cli_set_sim(doc, parts, 0, f["dp_value"], sim)
        else:
            _cli_unset_sim(doc, parts, 0, sim)
    else:
        _keyed_sim(doc, parts, 0, f["dp_set"], f["dp_value"], sim)
    return {
        "kind": "dotted_path",
        "valid": not refusal,
        "refusal": refusal,
        "segments": parts,
        "leaf_key": sim["leaf_key"],
        "greedy_hops": sim["greedy_hops"],
        "created_mappings": sim["created_mappings"],
        "changed": sim["changed"],
        "removed": sim["removed"],
        "shadowed": sim["shadowed"],
    }


def _is_env_config_key(key: str) -> bool:
    if "." in key:
        return False
    upper = key.upper()
    return (
        upper in ENV_CONFIG_KEYS
        or upper.endswith(ENV_CONFIG_KEY_SUFFIXES)
        or upper.startswith(ENV_CONFIG_KEY_PREFIX)
    )


def _is_secret_config_key(key: str) -> bool:
    leaf = key.rsplit(".", 1)[-1].lower().replace("-", "_")
    if _is_env_config_key(key):
        return not leaf.endswith(NON_SECRET_KEY_SUFFIXES)
    return leaf in SECRET_CONFIG_KEYS or leaf.endswith(SECRET_CONFIG_KEY_SUFFIXES)


def _env_route(f: dict) -> dict:
    key = f["er_key"]
    upper = key.upper()
    env_key = _is_env_config_key(key)
    credential = _is_secret_config_key(key) or f["er_meta_password"]
    env_setting = "." not in key and (bool(_ENV_SHAPE.match(key)) or f["er_registered"])
    to_env = credential or env_key or env_setting
    if credential:
        reason = "secret_name"
    elif env_key:
        reason = "env_config_key"
    elif _ENV_SHAPE.match(key):
        reason = "upper_snake_shape"
    elif f["er_registered"]:
        reason = "registered_name"
    else:
        reason = "yaml_key"
    may_be_mask = (
        f["er_value_is_mask"]
        or (f["er_password_name"] and f["er_mask_matches_stored"])
        or f["er_value_is_marker"]
    )
    if not f["er_password_name"]:
        mask_write_back = f["er_value_is_mask"]
    elif f["er_value_is_marker"]:
        mask_write_back = True
    else:
        mask_write_back = f["er_mask_matches_stored"]
    refused = to_env and credential and may_be_mask and mask_write_back
    return {
        "kind": "env_route",
        "destination": "dotenv" if to_env else "yaml",
        "reason": reason,
        "refusal": "redacted_mask" if refused else "",
        "env_name": upper if to_env else "",
        "credential_name": credential,
        "drop_yaml_copy": to_env,
    }


def _migration(f: dict) -> dict:
    current, latest = f["mg_current_ver"], f["mg_latest_ver"]
    floor_refused = (
        f["mg_explicit_version"] and current < SUPPORT_FLOOR_VERSION and current < latest
    )
    newer = f["mg_explicit_version"] and current > latest
    warnings: list[str] = []
    if newer:
        warnings.append("newer_stamp")
    elif floor_refused:
        warnings.append("support_floor")
    steps_run: list[int] = []
    failed: int | None = None
    if not floor_refused and not newer:
        unversioned = not f["mg_explicit_version"]
        for target in MIGRATION_STEPS:
            due = current < target or target in STAMP_INDEPENDENT_STEPS
            if not due or (unversioned and target not in LEGACY_KEY_STEPS):
                continue
            steps_run.append(target)
            if target in f["mg_failing_steps"]:
                if failed is None:
                    failed = target
                if f["mg_stop_at_failure"]:
                    break
    if failed is None:
        stamp_to: int | None = latest
    elif f["mg_explicit_version"]:
        stamp_to = max(current, failed - 1)
    else:
        stamp_to = None
    persist = (
        stamp_to is not None and current < stamp_to and not floor_refused and not newer
    )
    return {
        "kind": "migration",
        "floor_refused": floor_refused,
        "newer_stamp": newer,
        "warnings": warnings,
        "steps_run": steps_run,
        "failed_step": failed,
        "stamp_to": stamp_to,
        "persist_stamp": persist,
    }


def _profile_scope(f: dict) -> dict:
    normalized = f["ps_path"].replace("\\", "/").rstrip("/")
    name = normalized.rsplit("/", 1)[-1]
    is_user_layer = name == CONFIG_FILENAME
    home = normalized.rsplit("/", 1)[0] if "/" in normalized else ""
    unavailable = is_user_layer and not f["ps_backend_available"]
    backend_used = f["ps_backend_kind"] if is_user_layer else "file"
    destination_kind = (
        "backend_name" if is_user_layer and f["ps_backend_kind"] != "file" else "file_path"
    )
    return {
        "kind": "profile_scope",
        "is_user_layer": is_user_layer,
        "backend_used": backend_used,
        "home": home,
        "destination_kind": destination_kind,
        "profile_scoped": is_user_layer and not unavailable,
        "refusal": "backend_unavailable" if unavailable else "",
    }


_RECOMPUTE = {
    "write_mode": _write_mode,
    "read_guard": _read_guard,
    "dotted_path": _dotted_path,
    "env_route": _env_route,
    "migration": _migration,
    "profile_scope": _profile_scope,
}


# --------------------------------------------------------------------------- #
# Injected-fact cases
# --------------------------------------------------------------------------- #

def _facts(**over: Any) -> dict:
    base: dict[str, Any] = {
        "wm_existing": {}, "wm_proposed": {}, "wm_allow_omissions": False, "wm_creating": False,
        "gr_state": "missing", "gr_root_type": "", "gr_worker_snapshot": False,
        "gr_failed_kind": "", "gr_permission_error": False,
        "dp_doc": {}, "dp_path": "", "dp_set": True, "dp_via": "keyed", "dp_value": None,
        "er_key": "", "er_registered": False, "er_meta_password": False, "er_password_name": False,
        "er_value_is_mask": False, "er_value_is_marker": False, "er_mask_matches_stored": False,
        "mg_current_ver": 0, "mg_latest_ver": LATEST_CONFIG_VERSION, "mg_explicit_version": True,
        "mg_failing_steps": [], "mg_stop_at_failure": True,
        "ps_path": "", "ps_backend_kind": "file", "ps_backend_available": True,
    }
    base.update(over)
    return {key: base[key] for key in FACT_KEYS}


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert tuple(expected) == VERDICT_KEYS[kind], (kind, name, tuple(expected))
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── write mode (10) ──────────────────────────────────────────────────────────
    add("write_mode", "write_identical_copy_proceeds", _facts(
        wm_existing={"model": "x", "agent": {"enabled": True}},
        wm_proposed={"model": "x", "agent": {"enabled": True}}))
    add("write_mode", "write_additive_new_key_proceeds", _facts(
        wm_existing={"model": "x"}, wm_proposed={"model": "x", "display": {"skin": "ares"}}))
    add("write_mode", "write_additive_changed_scalar_proceeds", _facts(
        wm_existing={"model": "x"}, wm_proposed={"model": "y"}))
    add("write_mode", "write_additive_top_level_omission_refuses", _facts(
        wm_existing={"model": "x", "agent": {}}, wm_proposed={"model": "x"}))
    add("write_mode", "write_additive_nested_omission_refuses", _facts(
        wm_existing={"plugins": {"a": 1, "b": 2}}, wm_proposed={"plugins": {"a": 1}}))
    add("write_mode", "write_additive_mapping_to_scalar_refuses", _facts(
        wm_existing={"plugins": {"a": 1, "b": 2}}, wm_proposed={"plugins": "off"}))
    add("write_mode", "write_additive_empty_mapping_to_scalar_proceeds", _facts(
        wm_existing={"plugins": {}}, wm_proposed={"plugins": "off"}))
    add("write_mode", "write_replace_deletes_omissions", _facts(
        wm_existing={"model": "x", "agent": {}}, wm_proposed={"model": "x"},
        wm_allow_omissions=True))
    add("write_mode", "write_extra_content_only_on_create", _facts(
        wm_creating=True, wm_existing={}, wm_proposed={}))
    add("write_mode", "write_omission_display_truncates", _facts(
        wm_existing={f"k{i}": i for i in range(15)}, wm_proposed={}))

    # ── read guard (10) ──────────────────────────────────────────────────────────
    add("read_guard", "guard_missing_file_proceeds", _facts())
    add("read_guard", "guard_empty_file_proceeds", _facts(gr_state="empty"))
    add("read_guard", "guard_mapping_proceeds", _facts(gr_state="mapping"))
    add("read_guard", "guard_worker_snapshot_proceeds", _facts(
        gr_worker_snapshot=True, gr_state="unreadable_stat"))
    add("read_guard", "guard_unreadable_stat_refuses", _facts(gr_state="unreadable_stat"))
    add("read_guard", "guard_unreadable_read_refuses", _facts(gr_state="unreadable_read"))
    add("read_guard", "guard_parse_error_refuses", _facts(gr_state="parse_error"))
    add("read_guard", "guard_non_mapping_root_refuses", _facts(
        gr_state="non_mapping", gr_root_type="list"))
    add("read_guard", "guard_failed_read_oserror_refuses", _facts(
        gr_state="failed_read", gr_failed_kind="oserror", gr_permission_error=True))
    add("read_guard", "guard_failed_read_backend_unavailable_refuses", _facts(
        gr_state="failed_read", gr_failed_kind="system_exit"))

    # ── dotted path (13) ─────────────────────────────────────────────────────────
    add("dotted_path", "dotted_cli_set_flat", _facts(
        dp_path="model", dp_via="cli", dp_doc={"model": "x"}, dp_value="y"))
    add("dotted_path", "dotted_cli_set_creates_dicts", _facts(
        dp_path="display.skin", dp_via="cli", dp_doc={}, dp_value="ares"))
    add("dotted_path", "dotted_cli_set_greedy_literal", _facts(
        dp_path="models.grok-4.6.supports_vision", dp_via="cli",
        dp_doc={"models": {"grok-4.6": {"supports_vision": False}}}, dp_value=True))
    add("dotted_path", "dotted_cli_set_phantom_sibling_refuses", _facts(
        dp_path="models.grok-4.new", dp_via="cli",
        dp_doc={"models": {"grok-4.6": {"x": 1}}}, dp_value=1))
    add("dotted_path", "dotted_cli_set_numeric_list_index_navigates", _facts(
        dp_path="tools.0.name", dp_via="cli", dp_doc={"tools": [{"name": "a"}]}, dp_value="b"))
    add("dotted_path", "dotted_cli_set_non_numeric_list_index_refuses", _facts(
        dp_path="tools.first.name", dp_via="cli", dp_doc={"tools": [{"name": "a"}]}, dp_value="b"))
    add("dotted_path", "dotted_cli_set_list_index_out_of_range_refuses", _facts(
        dp_path="tools.5", dp_via="cli", dp_doc={"tools": ["a"]}, dp_value="b"))
    add("dotted_path", "dotted_cli_set_navigate_into_scalar_refuses", _facts(
        dp_path="model.leaf", dp_via="cli", dp_doc={"model": "x"}, dp_value="y"))
    add("dotted_path", "dotted_cli_unset_existing_nested", _facts(
        dp_path="models.grok-4.6.supports_vision", dp_via="cli", dp_set=False,
        dp_doc={"models": {"grok-4.6": {"supports_vision": True}}}))
    add("dotted_path", "dotted_keyed_set_creates_maps", _facts(
        dp_path="agent.limits.max", dp_via="keyed", dp_doc={}, dp_value=5))
    add("dotted_path", "dotted_keyed_set_replaces_list_parent", _facts(
        dp_path="tools.0.name", dp_via="keyed", dp_doc={"tools": [{"name": "a"}]}, dp_value="b"))
    add("dotted_path", "dotted_keyed_unset_missing_parent_noop", _facts(
        dp_path="agent.missing.key", dp_via="keyed", dp_set=False, dp_doc={}))
    add("dotted_path", "dotted_keyed_unset_greedy_literal_removes", _facts(
        dp_path="models.grok-4.6", dp_via="keyed", dp_set=False,
        dp_doc={"models": {"grok-4.6": {"x": 1}}}))
    add("dotted_path", "dotted_escaped_dot_is_one_segment", _facts(
        dp_path=r"models.grok\.4", dp_via="cli", dp_doc={"models": {"grok.4": 1}}, dp_value=2))

    # ── env route (12) ───────────────────────────────────────────────────────────
    add("env_route", "env_secret_api_key", _facts(er_key="OPENAI_API_KEY"))
    add("env_route", "env_secret_password", _facts(er_key="SUDO_PASSWORD"))
    add("env_route", "env_registered_mixed_case", _facts(
        er_key="discord_home_channel", er_registered=True))
    add("env_route", "env_bare_upper_snake_unregistered", _facts(er_key="HERMES_TIMEZONE"))
    add("env_route", "env_platform_setting_upper_snake", _facts(er_key="FEISHU_HOME_CHANNEL"))
    add("env_route", "env_config_key_non_secret_url", _facts(er_key="TOOL_GATEWAY_URL"))
    add("env_route", "env_ssh_host_non_secret", _facts(er_key="TERMINAL_SSH_HOST"))
    add("env_route", "env_plain_lowercase_is_yaml", _facts(er_key="model"))
    add("env_route", "env_dotted_key_is_yaml", _facts(er_key="display.skin"))
    add("env_route", "env_token_count_is_yaml", _facts(er_key="token_count"))
    add("env_route", "env_secret_redacted_mask_refused", _facts(
        er_key="OPENAI_API_KEY", er_value_is_mask=True))
    add("env_route", "env_password_marker_refused", _facts(
        er_key="SUDO_PASSWORD", er_password_name=True, er_value_is_marker=True))

    # ── migration (10) ───────────────────────────────────────────────────────────
    add("migration", "migration_current_version_no_steps", _facts(
        mg_current_ver=LATEST_CONFIG_VERSION, mg_explicit_version=True))
    add("migration", "migration_unversioned_only_legacy_steps", _facts(
        mg_current_ver=0, mg_explicit_version=False))
    add("migration", "migration_below_floor_refused", _facts(
        mg_current_ver=5, mg_explicit_version=True))
    add("migration", "migration_exactly_floor_runs_ladder", _facts(
        mg_current_ver=SUPPORT_FLOOR_VERSION, mg_explicit_version=True))
    add("migration", "migration_newer_stamp_refused", _facts(
        mg_current_ver=LATEST_CONFIG_VERSION + 7, mg_explicit_version=True))
    add("migration", "migration_mid_chain_runs_due_steps", _facts(
        mg_current_ver=40, mg_explicit_version=True))
    add("migration", "migration_stops_at_first_failure", _facts(
        mg_current_ver=40, mg_explicit_version=True, mg_failing_steps=[44]))
    add("migration", "migration_no_stop_runs_all_due_steps", _facts(
        mg_current_ver=40, mg_explicit_version=True, mg_failing_steps=[44],
        mg_stop_at_failure=False))
    add("migration", "migration_unversioned_failure_stays_unversioned", _facts(
        mg_current_ver=0, mg_explicit_version=False, mg_failing_steps=[46]))
    add("migration", "migration_stamp_independent_step_reruns", _facts(
        mg_current_ver=LATEST_CONFIG_VERSION, mg_explicit_version=True))

    # ── profile scope (8) ────────────────────────────────────────────────────────
    add("profile_scope", "scope_default_profile_file_backend", _facts(
        ps_path="/home/u/.hermes/config.yaml"))
    add("profile_scope", "scope_named_profile_remote_backend", _facts(
        ps_path="/home/u/.hermes/profiles/work/config.yaml",
        ps_backend_kind="remote", ps_backend_available=True))
    add("profile_scope", "scope_explicit_file_is_not_profile_layer", _facts(
        ps_path="/tmp/import.yaml"))
    add("profile_scope", "scope_unavailable_backend_fails_closed", _facts(
        ps_path="/home/u/.hermes/config.yaml", ps_backend_kind="remote",
        ps_backend_available=False))
    add("profile_scope", "scope_backend_kind_file_is_file_path", _facts(
        ps_path="/home/u/.hermes/config.yaml", ps_backend_kind="file"))
    add("profile_scope", "scope_filename_rule_is_case_sensitive", _facts(
        ps_path="/home/u/.hermes/Config.yaml"))
    add("profile_scope", "scope_state_db_is_explicit_file", _facts(
        ps_path="/home/u/.hermes/state.db"))
    add("profile_scope", "scope_windows_style_path", _facts(
        ps_path="C:/Users/u/.hermes/config.yaml"))

    names = [case["name"] for case in cases]
    assert len(names) == len(set(names)), "duplicate case names"
    for kind in KINDS:
        union: set[str] = set()
        for case in cases:
            if case["kind"] == kind:
                union |= set(case["expected"])
        assert union == set(VERDICT_KEYS[kind]), (kind, set(VERDICT_KEYS[kind]) ^ union)
    return cases


def _schema() -> dict:
    return {
        "note": (
            "All facts injected (no clock/env/fs/thread). Constants + field lists read with ast "
            "from the real config/config_backend/config_defaults/config_migrations sources; "
            "config_keys.rs is read (counted) but never duplicated. See module docstring."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "omission_show_limit": OMISSION_SHOW_LIMIT,
        "support_floor_version": SUPPORT_FLOOR_VERSION,
        "latest_config_version": LATEST_CONFIG_VERSION,
        "config_filename": CONFIG_FILENAME,
        "backend_env": BACKEND_ENV,
        "env_shape_re": ENV_SHAPE_RE,
        "known_backends": list(KNOWN_BACKENDS),
        "backend_kind_re": BACKEND_KIND_RE,
        "secret_config_keys": list(SECRET_CONFIG_KEYS),
        "secret_config_key_suffixes": list(SECRET_CONFIG_KEY_SUFFIXES),
        "non_secret_key_suffixes": list(NON_SECRET_KEY_SUFFIXES),
        "env_config_key_suffixes": list(ENV_CONFIG_KEY_SUFFIXES),
        "env_config_key_prefix": ENV_CONFIG_KEY_PREFIX,
        "env_config_keys": list(ENV_CONFIG_KEYS),
        "migration_steps": list(MIGRATION_STEPS),
        "legacy_key_steps": sorted(LEGACY_KEY_STEPS),
        "stamp_independent_steps": sorted(STAMP_INDEPENDENT_STEPS),
        "fix_perms": _assign_literal(_READ_ERRORS, "_FIX_PERMS"),
        "fix_yaml_template": _assign_literal(_READ_ERRORS, "_FIX_YAML"),
        "config_keys_contract_entries": _config_keys_contract_entries(),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    _OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
