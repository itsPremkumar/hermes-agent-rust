"""Record deterministic REST GET decisions for the Desktop boot endpoints.

The native decision core is ``rust/hermes_backend/src/gateway_rest.rs``. Every case below
is a pure mirror of real wire shapes read with :mod:`ast` from the pinned Python sources —
no import of a service, no clock, no config file, no state.db, no socket, no thread is
touched:

* ``hermes_cli/web_routers/config_env.py`` — ``GET /api/config`` (effective config,
  ``include_defaults``, drop internal ``_`` keys), ``GET /api/config/defaults``.
* ``hermes_cli/web_server_config.py`` — ``_normalize_config_for_web`` (``model`` flatten +
  ``model_context_length``).
* ``hermes_cli/config.py`` / ``hermes_cli/config_secret_display.py`` / ``agent/redact.py``
  — the structural secret-key predicates and mask parameters applied to the projection.
* ``tui_gateway/methods_session.py`` + ``tui_gateway/methods_profiles.py`` +
  ``persistence/conversation/sessions.py`` — the compact session row shape, the source
  deny-list, ``title`` / ``include_hidden`` / ``limit`` listing semantics.
* ``hermes_cli/web_routers/profiles.py`` — ``_profile_to_dict`` roster row and the
  ``{"profiles": [...]}`` body.
* ``hermes_cli/web_routers/status.py`` — the real ``GET /api/health`` body.
* ``hermes_cli/config_defaults.py`` — the top-level keys of ``DEFAULT_CONFIG``; the
  Desktop form subset allowed below is asserted to be a subset of them.

The Rust replay lives in ``rust/hermes_backend/tests/gateway_rest_parity.rs``; the
freshness guard is ``migration/test_gateway_rest_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_rest_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CONFIG_ROUTER = _REPO / "hermes_cli" / "web_routers" / "config_env.py"
_PROFILES_ROUTER = _REPO / "hermes_cli" / "web_routers" / "profiles.py"
_STATUS_ROUTER = _REPO / "hermes_cli" / "web_routers" / "status.py"
_WEB_CONFIG = _REPO / "hermes_cli" / "web_server_config.py"
_CONFIG_PY = _REPO / "hermes_cli" / "config.py"
_CONFIG_DEFAULTS = _REPO / "hermes_cli" / "config_defaults.py"
_SECRET_DISPLAY = _REPO / "hermes_cli" / "config_secret_display.py"
_REDACT = _REPO / "agent" / "redact.py"
_METHODS_SESSION = _REPO / "tui_gateway" / "methods_session.py"
_METHODS_PROFILES = _REPO / "tui_gateway" / "methods_profiles.py"
_SESSIONS_STORE = _REPO / "persistence" / "conversation" / "sessions.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_rest.json"

# Table keys (method is GET for every one; a non-GET request is a typed not_found).
PATH_CONFIG = "/api/config"
PATH_CONFIG_DEFAULTS = "/api/config/defaults"
PATH_SESSIONS = "/api/sessions"
PATH_PROFILES = "/api/profiles"
PATH_HEALTH = "/api/health"
PATH_STATUS = "/api/status"

PATHS = (PATH_CONFIG, PATH_CONFIG_DEFAULTS, PATH_SESSIONS, PATH_PROFILES, PATH_HEALTH,
         PATH_STATUS)

# Hard-coded mirrors of the ast-read source shapes. Import-time assertions below fail
# fixture generation on drift instead of letting a renamed wire field pass silently.
FACT_KEYS = ("config", "defaults", "sessions", "profiles", "health", "status")

DESKTOP_DEFAULT_SECTIONS = (
    "agent", "approvals", "desktop", "display", "model",
    "personalities", "stt", "terminal", "tts", "voice",
)

PROFILE_ROW_FIELDS = (
    "name", "path", "is_default", "model", "provider", "has_env", "skill_count",
    "gateway_running", "description", "description_auto", "display_name", "bot_title",
    "ui_meta", "distribution_name", "distribution_version", "distribution_source",
    "has_alias",
)

SESSION_ROW_FIELDS = (
    "id", "resolved_id", "title", "preview", "started_at", "message_count",
    "source", "_lineage_root_id", "live_message_count",
)

HEALTH_FIELDS = ("ok", "version", "displayVersion", "commit", "auth_required")

# GET /api/status machine-level rollup: only the fields a liveness/connection probe reads.
# Mirrored from the status dict in hermes_cli/web_routers/status.py (no bodies/secrets).
STATUS_FIELDS: tuple[str, ...] = (
    "version", "release_date", "config_version", "latest_config_version",
    "can_update_hermes", "gateway_running", "gateway_state", "active_sessions",
    "active_agents", "gateway_busy", "gateway_drainable", "import_keep_host",
    "auth_required", "nous_session_valid",
)
STATUS_TEXT_FIELDS = ("version", "release_date", "gateway_state")
STATUS_BOOL_FIELDS = ("can_update_hermes", "gateway_running", "gateway_busy",
                      "gateway_drainable", "auth_required", "nous_session_valid")

DENIED_SOURCES = ("kanban", "tool", "oneshot")

NORMALIZE_KEYS = ("model", "context_length", "default", "name", "model_context_length")
INTERNAL_KEY_PREFIX = "_"
MASK_HEAD = 4
MASK_TAIL = 4
MASK_FLOOR = 12
MASK_PLACEHOLDER = "***"
REDACT_DEPTH_CAP = 20

ERROR_KINDS = ("not_found", "bad_request")
ERROR_BODY_KEYS = ("detail",)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "/api/config": ("model", "model_context_length", "display", "agent", "voice",
                    "terminal", "desktop", "stt", "approvals", "api_key", "api_keys",
                    "provider_key", "headers", "mcp_servers", "tools", "nested", "FAL_KEY"),
    "/api/config/defaults": DESKTOP_DEFAULT_SECTIONS,
    "/api/sessions": ("sessions",),
    "/api/profiles": ("profiles",),
    "/api/health": HEALTH_FIELDS,
    "/api/status": STATUS_FIELDS,
}


# --------------------------------------------------------------------------- #
# Read real shapes (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _func(path: Path, name: str) -> ast.FunctionDef:
    for node in ast.walk(_tree(path)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node  # type: ignore[return-value]
    raise AssertionError(f"{path.name}: function {name} not found")


def _return_dict(node: ast.AST) -> ast.Dict:
    for child in ast.walk(node):
        if isinstance(child, ast.Return) and isinstance(child.value, ast.Dict):
            return child.value
    raise AssertionError("no literal dict returned")


def _dict_keys(node: ast.Dict) -> list[str]:
    """Keys in source order, expanding ``**{...}`` / ``**(x if ... else {..})`` inline."""
    out: list[str] = []
    for key, value in zip(node.keys, node.values):
        if isinstance(key, ast.Constant) and isinstance(key.value, str):
            out.append(key.value)
        elif key is None:
            for sub in ast.walk(value):
                if isinstance(sub, ast.Dict):
                    out.extend(
                        item.value for item in sub.keys
                        if isinstance(item, ast.Constant) and isinstance(item.value, str)
                    )
    return out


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
        if any(isinstance(target, ast.Name) and target.id == name for target in targets):
            return ast.literal_eval(value)
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _module_dict_keys(path: Path, name: str) -> tuple[str, ...]:
    for node in _tree(path).body:
        if not isinstance(node, ast.Assign) or not isinstance(node.value, ast.Dict):
            continue
        if any(isinstance(target, ast.Name) and target.id == name for target in node.targets):
            return tuple(
                key.value for key in node.value.keys
                if isinstance(key, ast.Constant) and isinstance(key.value, str)
            )
    raise AssertionError(f"{path.name}: dict assignment {name} not found")


def _string_constants(node: ast.AST) -> set[str]:
    return {
        child.value for child in ast.walk(node)
        if isinstance(child, ast.Constant) and isinstance(child.value, str)
    }


def _compile_pattern(path: Path, name: str) -> re.Pattern[str]:
    for node in ast.walk(_tree(path)):
        if not isinstance(node, ast.Assign) or not isinstance(node.value, ast.Call):
            continue
        if not any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            continue
        call = node.value
        if isinstance(call.func, ast.Attribute) and call.func.attr == "compile" and call.args:
            pattern = call.args[0]
            if isinstance(pattern, ast.Constant) and isinstance(pattern.value, str):
                return re.compile(pattern.value)
    raise AssertionError(f"{path.name}: re.compile assignment {name} not found")


def _mask_parameters() -> dict[str, Any]:
    fn = _func(_REDACT, "mask_secret")
    args = fn.args
    names = [arg.arg for arg in args.args] + [arg.arg for arg in args.kwonlyargs]
    defaults: list[ast.expr | None] = (
        [None] * (len(args.args) - len(args.defaults)) + list(args.defaults)
    ) + list(args.kw_defaults)
    return {
        name: ast.literal_eval(default)
        for name, default in zip(names, defaults)
        if default is not None and name != "value"
    }


def _redact_depth_cap() -> int:
    for node in ast.walk(_func(_SECRET_DISPLAY, "redact_config_value")):
        if (
            isinstance(node, ast.Compare)
            and isinstance(node.left, ast.Name)
            and node.left.id == "_depth"
            and len(node.comparators) == 1
            and isinstance(node.comparators[0], ast.Constant)
        ):
            return int(node.comparators[0].value)
    raise AssertionError("config_secret_display: depth cap not found")


def _config_secret_predicates() -> tuple[frozenset[str], tuple[str, ...], tuple[str, ...]]:
    found: dict[str, Any] = {}
    for node in _tree(_CONFIG_PY).body:
        if not isinstance(node, ast.Assign) or len(node.targets) != 1:
            continue
        target = node.targets[0]
        if not isinstance(target, ast.Name):
            continue
        if target.id == "_SECRET_CONFIG_KEYS" and isinstance(node.value, ast.Call):
            found[target.id] = frozenset(ast.literal_eval(node.value.args[0]))
        elif target.id in ("_SECRET_CONFIG_KEY_SUFFIXES", "_NON_SECRET_KEY_SUFFIXES"):
            found[target.id] = tuple(ast.literal_eval(node.value))
    return (
        found["_SECRET_CONFIG_KEYS"],
        found["_SECRET_CONFIG_KEY_SUFFIXES"],
        found["_NON_SECRET_KEY_SUFFIXES"],
    )


def _profile_fields() -> tuple[str, ...]:
    return tuple(_dict_keys(_return_dict(_func(_PROFILES_ROUTER, "_profile_to_dict"))))


def _health_fields() -> tuple[str, ...]:
    return tuple(_dict_keys(_return_dict(_func(_STATUS_ROUTER, "get_health"))))


def _session_fields() -> tuple[str, ...]:
    head = _dict_keys(_return_dict(_func(_METHODS_SESSION, "_session_row_summary")))
    tail = _dict_keys(_return_dict(_func(_METHODS_PROFILES, "_display_count_field")))
    return tuple(head + tail)


# Import-time drift assertions: constants above must equal the real source lists.
assert _profile_fields() == PROFILE_ROW_FIELDS
assert _health_fields() == HEALTH_FIELDS
assert _session_fields() == SESSION_ROW_FIELDS
assert tuple(_assign_literal(_SESSIONS_STORE, "INTERNAL_LISTING_SOURCES")) == DENIED_SOURCES
assert set(DESKTOP_DEFAULT_SECTIONS) <= set(_module_dict_keys(_CONFIG_DEFAULTS, "DEFAULT_CONFIG"))
assert set(NORMALIZE_KEYS) <= _string_constants(_func(_WEB_CONFIG, "_normalize_config_for_web"))
assert INTERNAL_KEY_PREFIX in _string_constants(_func(_CONFIG_ROUTER, "get_config"))
assert _mask_parameters() == {
    "head": MASK_HEAD, "tail": MASK_TAIL, "floor": MASK_FLOOR,
    "placeholder": MASK_PLACEHOLDER, "empty": "",
}
assert _redact_depth_cap() == REDACT_DEPTH_CAP
_EXACT_KEYS, _KEY_SUFFIXES, _NON_SECRET_SUFFIXES = _config_secret_predicates()
assert _EXACT_KEYS == frozenset({
    "api_key", "apikey", "key", "token", "access_token", "refresh_token", "id_token",
    "secret", "client_secret", "password", "passwd", "authorization", "private_key",
    "bearer", "jwt",
})
assert _KEY_SUFFIXES == ("_api_key", "_token", "_secret", "_password", "_key", "_access_key")
assert _NON_SECRET_SUFFIXES == ("_url", "_host", "_user", "_id", "_domain", "_scheme")

_ENV_PLACEHOLDER_RE = _compile_pattern(_CONFIG_PY, "_ENV_PLACEHOLDER_RE")
_DISPLAY_CONTROL_RE = _compile_pattern(_REDACT, "_DISPLAY_CONTROL_RE")
_ENV_PLACEHOLDER_SOURCE = r"^\$\{[A-Za-z_][A-Za-z0-9_]*\}$"
assert _ENV_PLACEHOLDER_RE.pattern == _ENV_PLACEHOLDER_SOURCE


# --------------------------------------------------------------------------- #
# Pure mirrors (all values injected)
# --------------------------------------------------------------------------- #

class _Refusal(Exception):
    def __init__(self, kind: str, detail: str) -> None:
        super().__init__(detail)
        self.kind = kind
        self.detail = detail


def _deep_merge(base: Any, overlay: Any) -> Any:
    if isinstance(base, dict) and isinstance(overlay, dict):
        out = copy.deepcopy(base)
        for key, value in overlay.items():
            out[key] = _deep_merge(out[key], value) if key in out else copy.deepcopy(value)
        return out
    return copy.deepcopy(overlay)


def _normalize_config(raw: Any) -> Any:
    if not isinstance(raw, dict):
        return copy.deepcopy(raw)
    out = copy.deepcopy(raw)
    model = out.get("model")
    if isinstance(model, dict):
        length = model.get("context_length", 0)
        out["model"] = model.get("default", model.get("name", ""))
        out["model_context_length"] = length if isinstance(length, int) and not isinstance(length, bool) else 0
    else:
        out["model_context_length"] = 0
    return out


def _is_secret_config_key(key: str) -> bool:
    leaf = key.rsplit(".", 1)[-1].lower().replace("-", "_")
    if leaf.endswith(_NON_SECRET_SUFFIXES):
        return False
    return leaf in _EXACT_KEYS or leaf.endswith(_KEY_SUFFIXES)


def _maskable_text(value: Any) -> str:
    if isinstance(value, bool) or value is None:
        return ""
    if isinstance(value, (int, float)):
        return str(value)
    return value if isinstance(value, str) else ""


def _mask_secret(value: str) -> str:
    stripped = _DISPLAY_CONTROL_RE.sub("", value)
    if not stripped:
        return ""
    if len(stripped) < MASK_FLOOR:
        return MASK_PLACEHOLDER
    return f"{stripped[:MASK_HEAD]}...{stripped[-MASK_TAIL:]}"


def _redact(value: Any, depth: int = 0) -> Any:
    if depth > REDACT_DEPTH_CAP:
        return copy.deepcopy(value)
    if isinstance(value, dict):
        out: dict[str, Any] = {}
        for key, child in value.items():
            text = _maskable_text(child)
            if (
                isinstance(key, str)
                and _is_secret_config_key(key)
                and text
                and not _ENV_PLACEHOLDER_RE.match(text)
            ):
                out[key] = _mask_secret(text)
            else:
                out[key] = _redact(child, depth + 1)
        return out
    if isinstance(value, list):
        return [_redact(child, depth + 1) for child in value]
    return copy.deepcopy(value)


def _config_body(f: dict, query: dict) -> dict:
    include_defaults = _query_bool(query, "include_defaults", True)
    effective = _deep_merge(f["config"]["defaults"], f["config"]["config"]) if include_defaults else f["config"]["config"]
    normalized = _normalize_config(effective)
    if not isinstance(normalized, dict):
        return {}
    visible = {
        key: value for key, value in normalized.items()
        if not key.startswith(INTERNAL_KEY_PREFIX)
    }
    # Redact the WHOLE object: secret detection reads the key names, so redacting
    # each value in isolation would silently leak a top-level `api_key`.
    return _redact(visible)


def _defaults_body(f: dict, _query: dict) -> dict:
    defaults = f["defaults"]["defaults"]
    if not isinstance(defaults, dict):
        return {}
    return {key: copy.deepcopy(defaults[key]) for key in DESKTOP_DEFAULT_SECTIONS if key in defaults}


def _query_bool(query: dict, key: str, default: bool) -> bool:
    if key not in query:
        return default
    raw = query[key]
    if isinstance(raw, bool):
        return raw
    if isinstance(raw, (int, float)) and raw in (0, 1):
        return bool(raw)
    if isinstance(raw, str):
        folded = raw.strip().lower()
        if folded in ("true", "1", "yes", "on"):
            return True
        if folded in ("false", "0", "no", "off"):
            return False
    raise _Refusal("bad_request", f"{key} must be a boolean")


def _query_int(query: dict, key: str, default: int) -> int:
    if key not in query:
        return default
    raw = query[key]
    if isinstance(raw, bool):
        raise _Refusal("bad_request", f"{key} must be an integer")
    if isinstance(raw, int):
        return raw
    if isinstance(raw, str):
        try:
            return int(raw.strip())
        except ValueError:
            pass
    raise _Refusal("bad_request", f"{key} must be an integer")


def _summary(row: dict, include_live: bool) -> dict:
    out: dict[str, Any] = {
        "id": row.get("id") or "",
    }
    if row.get("resolved_id"):
        out["resolved_id"] = row["resolved_id"]
    out.update({
        "title": row.get("title") or "",
        "preview": row.get("preview") or "",
        "started_at": row.get("started_at") or 0,
        "message_count": row.get("message_count") or 0,
        "source": row.get("source") or "",
        "_lineage_root_id": row.get("_lineage_root_id"),
    })
    if include_live and row.get("live_message_count") is not None:
        out["live_message_count"] = row["live_message_count"]
    return out


def _denied(source: str) -> bool:
    return (source or "").strip().lower() in DENIED_SOURCES


def _sessions_body(f: dict, query: dict) -> dict:
    title = str(query.get("title") or "").strip()
    limit = _query_int(query, "limit", 200)
    if limit < 0:
        raise _Refusal("bad_request", "limit must be >= 0")
    include_hidden = _query_bool(query, "include_hidden", False)
    include_subagents = _query_bool(query, "include_subagents", False)
    rows = f["sessions"]["rows"]

    if title:
        # `_session_list_by_title`: hidden rows resolve; archived/denied do not.
        for row in rows:
            if (
                row.get("title") == title
                and not row.get("archived")
                and not row.get("closed")
                and not _denied(row.get("source") or "")
            ):
                return {"sessions": [_summary(row, True)]}
        return {"sessions": []}

    kept: list[dict] = []
    for row in rows:
        if _denied(row.get("source") or "") and not include_subagents:
            continue
        if not include_hidden and (row.get("hidden") or row.get("archived")):
            continue
        if row.get("closed"):
            continue
        kept.append(row)
    kept.sort(
        key=lambda row: row.get("last_active") or row.get("started_at") or 0,
        reverse=True,
    )  # Python's sort is stable; equal keys keep the injected order.
    return {"sessions": [_summary(row, False) for row in kept[: max(0, limit)]]}


def _profiles_body(f: dict, _query: dict) -> dict:
    return {"profiles": [
        {key: copy.deepcopy(row.get(key)) for key in PROFILE_ROW_FIELDS}
        for row in f["profiles"]["profiles"]
    ]}


def _health_body(f: dict, _query: dict) -> dict:
    health = f["health"]
    return {
        "ok": True,
        "version": health.get("version") or "",
        "displayVersion": health.get("displayVersion") or "",
        "commit": health.get("commit") or "",
        "auth_required": bool(health.get("auth_required", False)),
    }


def _status_body(f: dict, _query: dict) -> dict:
    status = f["status"]
    return {
        key: (str(status.get(key) or "") if key in STATUS_TEXT_FIELDS
              else bool(status.get(key, False)) if key in STATUS_BOOL_FIELDS
              else int(status.get(key) or 0))
        for key in STATUS_FIELDS
    }


def _mirror_dispatch(facts: dict, request: dict) -> dict:
    """Table lookup + typed refusals, mirroring the Rust path→handler dispatch."""
    method, path = request["method"], request["path"]
    if method != "GET":
        raise _Refusal("not_found", f"No such API endpoint: {method} {path}")
    handler = _RECOMPUTE.get(path)
    if handler is None:
        raise _Refusal("not_found", f"No such API endpoint: {path}")
    return handler(facts, request["query"])


_RECOMPUTE = {
    PATH_CONFIG: _config_body,
    PATH_CONFIG_DEFAULTS: _defaults_body,
    PATH_SESSIONS: _sessions_body,
    PATH_PROFILES: _profiles_body,
    PATH_HEALTH: _health_body,
    PATH_STATUS: _status_body,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _session_row(
    sid: str, *, title: str = "", preview: str = "", started: float = 1000.0,
    active: float = 0.0, count: int = 0, source: str = "tui", resolved: str | None = None,
    root: str | None = None, live: int | None = None, hidden: bool = False,
    archived: bool = False, closed: bool = False,
) -> dict:
    return {
        "id": sid, "resolved_id": resolved, "title": title, "preview": preview,
        "started_at": started, "message_count": count, "source": source,
        "_lineage_root_id": root, "live_message_count": live,
        "last_active": active, "hidden": hidden, "archived": archived, "closed": closed,
    }


def _profile_row(name: str, **overrides: Any) -> dict:
    row: dict[str, Any] = {
        "name": name,
        "path": f"/hermes/profiles/{name}",
        "is_default": name == "default",
        "model": None,
        "provider": None,
        "has_env": False,
        "skill_count": 0,
        "gateway_running": False,
        "description": "",
        "description_auto": False,
        "display_name": name,
        "bot_title": "",
        "ui_meta": {},
        "distribution_name": None,
        "distribution_version": None,
        "distribution_source": None,
        "has_alias": False,
    }
    assert tuple(row) == PROFILE_ROW_FIELDS
    row.update(overrides)
    return row


def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "config": {"config": {}, "defaults": {}},
        "defaults": {"defaults": {}},
        "sessions": {"rows": []},
        "profiles": {"profiles": []},
        "health": {"version": "0.30.0", "displayVersion": "v0.30.0",
                   "commit": "abc1234", "auth_required": False},
        "status": {"version": "0.30.0", "release_date": "2026-11-01",
                   "config_version": 43, "latest_config_version": 43,
                   "gateway_running": True, "gateway_state": "running",
                   "import_keep_host": 1, "auth_required": False},
    }
    assert tuple(base) == FACT_KEYS
    for key, value in overrides.items():
        group, field = key.split(".", 1)
        base[group][field] = value
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(
        path: str, name: str, facts: dict, query: dict | None = None, *,
        method: str = "GET", kind: str | None = None,
    ) -> None:
        request = {"method": method, "path": path, "query": query or {}}
        try:
            expected = {"status": 200, "body": _mirror_dispatch(facts, request)}
        except _Refusal as refusal:
            expected = {"status": 404 if refusal.kind == "not_found" else 400,
                        "body": {"detail": refusal.detail}}
        case_kind = kind or ("bad_request" if expected["status"] == 400 else path)
        assert set(expected) == {"status", "body"}
        cases.append({
            "kind": case_kind,
            "name": name,
            "request": request,
            "input": facts,
            "expected": expected,
        })

    # ── GET /api/config (7) ────────────────────────────────────────────────────
    add("/api/config", "config_effective_merge_defaults", _facts(
        **{"config.config": {
            "model": "user-model",
            "display": {"theme": "dark"},
            "agent": {"reasoning_effort": "high"},
        }, "config.defaults": {
            "model": "default-model",
            "display": {"theme": "light", "language": "en"},
            "voice": {"silence_duration": 3.0},
        }}))
    add("/api/config", "config_include_defaults_false", _facts(
        **{"config.config": {
            "model": {"default": "raw-model", "context_length": 64000},
            "display": {"theme": "dark"},
        }, "config.defaults": {"model": "default-model", "display": {"theme": "light"}}}),
        {"include_defaults": "false"})
    add("/api/config", "config_model_dict_uses_name_fallback", _facts(
        **{"config.config": {"model": {"name": "named-model"}}}))
    add("/api/config", "config_model_dict_context_length", _facts(
        **{"config.config": {"model": {"default": "gpt-4o", "context_length": 128000}}}))
    add("/api/config", "config_secret_leaves_masked", _facts(**{"config.config": {
        "api_key": "sk-abcdefghijklmnopqrstuvwxyz",
        "provider_key": "short",
        "FAL_KEY": "${FAL_KEY}",
        "nested": {"client_secret": "9876543210abcdef", "token_count": 7},
        "headers": {"X-API-Key": "abcdefghijklmnop"},
        "mcp_servers": {"srv": {"env": {"AWS_SECRET_ACCESS_KEY": "1234567890abcdef"}}},
        "tools": [{"password": "12345678901234"}, {"token": "zz"}],
    }}))
    add("/api/config", "config_internal_top_level_keys_dropped", _facts(
        **{"config.config": {"model": "m", "_cache": "secret-cache",
                             "nested": {"_inner": "kept"}}}))
    add("/api/config", "config_empty_projection", _facts())

    # ── GET /api/config/defaults (3) ───────────────────────────────────────────
    add("/api/config/defaults", "defaults_full_subset", _facts(
        **{"defaults.defaults": {
            key: {"value": key} for key in (*DESKTOP_DEFAULT_SECTIONS, "cron", "logging")
        }}))
    add("/api/config/defaults", "defaults_sparse_subset", _facts(
        **{"defaults.defaults": {
            "display": {"personality": "none"},
            "voice": {"stop_phrases": ["stop"], "silence_duration": 3.0},
        }}))
    add("/api/config/defaults", "defaults_empty", _facts())

    # ── GET /api/sessions (9) ──────────────────────────────────────────────────
    add("/api/sessions", "sessions_recency_order_and_filters", _facts(**{"sessions.rows": [
        _session_row("old", started=100.0, active=100.0, title="old"),
        _session_row("hidden", started=200.0, active=400.0, hidden=True),
        _session_row("new", started=300.0, active=300.0, title="new"),
        _session_row("archived", started=400.0, active=200.0, archived=True),
        _session_row("closed", started=500.0, active=150.0, closed=True),
    ]}))
    add("/api/sessions", "sessions_include_hidden_readmits", _facts(**{"sessions.rows": [
        _session_row("plain", started=100.0, active=400.0),
        _session_row("hidden", started=200.0, active=300.0, hidden=True),
    ]}), {"include_hidden": True})
    add("/api/sessions", "sessions_limit_window", _facts(**{"sessions.rows": [
        _session_row("s-1", started=100.0, active=500.0),
        _session_row("s-2", started=200.0, active=400.0),
        _session_row("s-3", started=300.0, active=300.0),
    ]}), {"limit": "2"})
    add("/api/sessions", "sessions_title_resolves_hidden_lineage", _facts(**{"sessions.rows": [
        _session_row("bot", title="Bot Chat", hidden=True, resolved="tip-1",
                     root="bot", live=11, preview="latest"),
        _session_row("other", title="Other", active=900.0),
    ]}), {"title": " Bot Chat "})
    add("/api/sessions", "sessions_title_archived_returns_empty", _facts(**{"sessions.rows": [
        _session_row("bot", title="Bot Chat", archived=True),
    ]}), {"title": "Bot Chat"})
    add("/api/sessions", "sessions_denied_sources_and_subagents", _facts(**{"sessions.rows": [
        _session_row("human", active=500.0, source="tui"),
        _session_row("w-kanban", active=400.0, source="kanban"),
        _session_row("w-tool", active=300.0, source="tool"),
        _session_row("w-oneshot", active=200.0, source="oneshot"),
    ]}))
    add("/api/sessions", "sessions_include_subagents_readmits", _facts(**{"sessions.rows": [
        _session_row("human", active=500.0, source="tui"),
        _session_row("w-kanban", active=400.0, source="kanban"),
    ]}), {"include_subagents": True})
    add("/api/sessions", "sessions_stable_ties", _facts(**{"sessions.rows": [
        _session_row("first", active=300.0),
        _session_row("second", active=300.0),
        _session_row("third", active=100.0),
    ]}))
    add("/api/sessions", "sessions_negative_limit_rejected", _facts(), {"limit": -1},
        kind="bad_request")
    add("/api/sessions", "sessions_bad_bool_rejected", _facts(), {"include_hidden": "maybe"},
        kind="bad_request")

    # ── GET /api/profiles (3) ──────────────────────────────────────────────────
    add("/api/profiles", "profiles_two_rows", _facts(**{"profiles.profiles": [
        _profile_row("default", model="gpt-4o", provider="openai", has_env=True,
                     skill_count=3, gateway_running=True, display_name="Main",
                     bot_title="Bot Chat", ui_meta={"hermes-bots": {"enabled": True}},
                     has_alias=True),
        _profile_row("work", description="Work stuff", description_auto=True,
                     distribution_name="brew", distribution_version="1.0",
                     distribution_source="formula"),
    ]}))
    add("/api/profiles", "profiles_sparse_row", _facts(**{"profiles.profiles": [
        _profile_row("default"),
    ]}))
    add("/api/profiles", "profiles_empty", _facts())

    # ── GET /api/health (2) ────────────────────────────────────────────────────
    add("/api/health", "health_plain", _facts())
    add("/api/health", "health_auth_required", _facts(**{"health.auth_required": True}))

    # ── GET /api/status (2) ────────────────────────────────────────────────────
    add("/api/status", "status_live_gateway", _facts(**{"status.version": "0.31.0",
        "status.active_sessions": 3, "status.active_agents": 2,
        "status.gateway_busy": False, "status.gateway_drainable": True}))
    add("/api/status", "status_defaults", _facts(**{
        "status.version": "", "status.gateway_state": "", "status.active_sessions": 0,
        "status.gateway_running": False, "status.config_version": 0,
    }))

    # ── Typed errors (2) ───────────────────────────────────────────────────────
    for name, request in (
        ("unknown_path", {"method": "GET", "path": "/api/nope", "query": {}}),
        ("non_get_method", {"method": "POST", "path": "/api/config", "query": {}}),
    ):
        try:
            _mirror_dispatch(_facts(), request)
            raise AssertionError(f"{name}: expected a typed refusal")
        except _Refusal as refusal:
            expected = {"status": 404, "body": {"detail": refusal.detail}}
        cases.append({
            "kind": "not_found", "name": name, "request": request,
            "input": _facts(), "expected": expected,
        })

    # Allowlists must cover every emitted field, and every recorded kind is unique.
    for case in cases:
        body = case["expected"]["body"]
        allow = ERROR_BODY_KEYS if case["kind"] in ERROR_KINDS else VERDICT_KEYS[case["request"]["path"]]
        assert set(body) <= set(allow), (case["name"], set(body) ^ set(allow))
        if case["request"]["path"] == "/api/sessions" and case["kind"] == "/api/sessions":
            for row in body["sessions"]:
                assert set(row) <= set(SESSION_ROW_FIELDS), case["name"]
        if case["request"]["path"] == "/api/profiles" and case["kind"] == "/api/profiles":
            for row in body["profiles"]:
                assert set(row) <= set(PROFILE_ROW_FIELDS), case["name"]
        assert set(case["input"]) == set(FACT_KEYS)
    assert len({case["name"] for case in cases}) == len(cases)
    return cases


def _schema() -> dict:
    config_keys: set[str] = set()
    for case in _cases():
        if case["kind"] == "/api/config":
            config_keys |= set(case["expected"]["body"])
    verdict_keys = dict(VERDICT_KEYS)
    verdict_keys["/api/config"] = tuple(sorted(config_keys))
    return {
        "note": (
            "All values injected (no clock/env/config/db/fs/socket/thread). Field lists "
            "read with ast from hermes_cli/web_routers/{config_env,profiles,status}.py, "
            "hermes_cli/{web_server_config,config,config_defaults,config_secret_display}.py, "
            "agent/redact.py, tui_gateway/{methods_session,methods_profiles}.py and "
            "persistence/conversation/sessions.py."
        ),
        "paths": list(PATHS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {path: list(keys) for path, keys in verdict_keys.items()},
        "profile_row_fields": list(PROFILE_ROW_FIELDS),
        "session_row_fields": list(SESSION_ROW_FIELDS),
        "health_fields": list(HEALTH_FIELDS),
        "status_fields": list(STATUS_FIELDS),
        "default_sections": list(DESKTOP_DEFAULT_SECTIONS),
        "normalize_keys": list(NORMALIZE_KEYS),
        "internal_key_prefix": INTERNAL_KEY_PREFIX,
        "denied_sources": list(DENIED_SOURCES),
        "mask": {"head": MASK_HEAD, "tail": MASK_TAIL, "floor": MASK_FLOOR,
                 "placeholder": MASK_PLACEHOLDER, "depth_cap": REDACT_DEPTH_CAP},
        "error_kinds": list(ERROR_KINDS),
        "error_body_keys": list(ERROR_BODY_KEYS),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    cases = _cases()
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
