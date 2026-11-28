"""Record deterministic NON-GET dashboard / webapp REST decisions.

The native decision core is ``rust/hermes_backend/src/gateway_dashboard.rs``. Every case
below is a pure mirror of real wire shapes read with :mod:`ast` from the pinned Python
sources — no import of a service, no clock, no config file, no state.db, no socket, no
thread and no token/grant minting is touched:

* ``hermes_cli/web_routers/{config_env,sessions,cron,messaging,skills,dashboard_ui}.py`` —
  the routed writes (method + path) and handler validation details.
* ``hermes_cli/web_models.py`` — the request body models (required / optional fields).
* ``hermes_cli/web_server.py`` — the single session-token auth scheme, the public-path
  allowlist import and the per-surface ``_route_on`` gate.
* ``hermes_cli/web_server_dashboard.py`` — the plugin forwarding surface (documented).
* ``hermes_cli/web_routers/_common.py`` — ``destructive_profile`` (400 on an unbound
  multiplexed profile), ``_require_token`` call sites and the redacted-write detail.
* ``hermes_cli/dashboard_auth/public_paths.py`` — the public ``/api/*`` allowlist; the cron
  fire webhook is public but carries its own NAS JWT grant.
* ``hermes_cli/web_server_profiles.py`` — unknown profile -> 404, invalid name -> 400.
* ``hermes_cli/web_server_sessions.py`` — mutation identity (409), authority status table
  and the idempotent ``already_absent`` delete path.
* ``hermes_cli/web_server_cron.py`` — cron update allowlist and create/update validation.
* ``hermes_cli/config_credential_values.py`` — the redacted-value mask shapes refused on
  config writes; ``_common.py`` supplies the env-write preview sentinel shape.

The Rust replay lives in ``rust/hermes_backend/tests/gateway_dashboard_parity.rs``; the
freshness guard is ``migration/test_gateway_dashboard_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_dashboard_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]

_CONFIG_ENV = _REPO / "hermes_cli" / "web_routers" / "config_env.py"
_SESSIONS_ROUTER = _REPO / "hermes_cli" / "web_routers" / "sessions.py"
_CRON_ROUTER = _REPO / "hermes_cli" / "web_routers" / "cron.py"
_MESSAGING_ROUTER = _REPO / "hermes_cli" / "web_routers" / "messaging.py"
_SKILLS_ROUTER = _REPO / "hermes_cli" / "web_routers" / "skills.py"
_PLUGINS_ROUTER = _REPO / "hermes_cli" / "web_routers" / "dashboard_ui.py"
_WEB_MODELS = _REPO / "hermes_cli" / "web_models.py"
_WEB_SERVER = _REPO / "hermes_cli" / "web_server.py"
_WEB_SERVER_DASHBOARD = _REPO / "hermes_cli" / "web_server_dashboard.py"
_COMMON = _REPO / "hermes_cli" / "web_routers" / "_common.py"
_PUBLIC_PATHS = _REPO / "hermes_cli" / "dashboard_auth" / "public_paths.py"
_PROFILES_SERVER = _REPO / "hermes_cli" / "web_server_profiles.py"
_SESSIONS_SERVER = _REPO / "hermes_cli" / "web_server_sessions.py"
_CRON_SERVER = _REPO / "hermes_cli" / "web_server_cron.py"
_CREDENTIAL_VALUES = _REPO / "hermes_cli" / "config_credential_values.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_dashboard.json"

# --------------------------------------------------------------------------- #
# Mirrored vocabulary (must equal the Rust constants; asserted below where possible)
# --------------------------------------------------------------------------- #

AUTH_SESSION = "session"
AUTH_SESSION_EXPLICIT = "session_explicit"
AUTH_CRON_FIRE_JWT = "cron_fire_jwt"

PROFILE_OPTIONAL = "optional"
PROFILE_EXPLICIT = "explicit"

IDEM_NONE = "none"
IDEM_ALREADY_ABSENT = "already_absent"
IDEM_MUTATION_IDENTITY = "mutation_identity"
IDEM_GONE_OK = "gone_ok"

BODY_CONFIG_SET = "config_set"
BODY_ENV_SET = "env_set"
BODY_ENV_UNSET = "env_unset"
BODY_ENV_REVEAL = "env_reveal"
BODY_SESSION_MUTATE = "session_mutate"
BODY_SESSION_BULK_DELETE = "session_bulk_delete"
BODY_SESSION_PRUNE = "session_prune"
BODY_CRON_CREATE = "cron_create"
BODY_CRON_UPDATE = "cron_update"
BODY_CRON_TARGET = "cron_target"
BODY_CRON_FIRE = "cron_fire"
BODY_PLUGIN_INSTALL = "plugin_install"
BODY_PLUGIN_NAMED = "plugin_named"
BODY_PLUGIN_PROVIDERS = "plugin_providers"
BODY_SKILL_CREATE = "skill_create"
BODY_SKILL_INSTALL = "skill_install"
BODY_SKILL_LOCK = "skill_lock"
BODY_MESSAGING_PLATFORM = "messaging_platform"
BODY_TELEGRAM_START = "telegram_start"

ERROR_DETAIL = "detail"
ERROR_ERROR = "error"

# (id, method, path, body, auth, profile, secret_guard, idempotency, error_body)
CATALOG: tuple[tuple[str, str, str, str, str, str, bool, str, str], ...] = (
    ("config_set", "PUT", "/api/config", BODY_CONFIG_SET, AUTH_SESSION, PROFILE_OPTIONAL, True, IDEM_NONE, ERROR_DETAIL),
    ("config_env_set", "PUT", "/api/env", BODY_ENV_SET, AUTH_SESSION, PROFILE_OPTIONAL, True, IDEM_NONE, ERROR_DETAIL),
    ("config_env_unset", "DELETE", "/api/env", BODY_ENV_UNSET, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("config_env_reveal", "POST", "/api/env/reveal", BODY_ENV_REVEAL, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("session_bulk_delete", "POST", "/api/sessions/bulk-delete", BODY_SESSION_BULK_DELETE, AUTH_SESSION, PROFILE_EXPLICIT, False, IDEM_NONE, ERROR_DETAIL),
    ("session_prune", "POST", "/api/sessions/prune", BODY_SESSION_PRUNE, AUTH_SESSION, PROFILE_EXPLICIT, False, IDEM_NONE, ERROR_DETAIL),
    ("session_delete", "DELETE", "/api/sessions/{session_id}", BODY_SESSION_MUTATE, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_ALREADY_ABSENT, ERROR_DETAIL),
    ("session_rename", "PATCH", "/api/sessions/{session_id}", BODY_SESSION_MUTATE, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_MUTATION_IDENTITY, ERROR_DETAIL),
    ("cron_fire", "POST", "/api/cron/fire", BODY_CRON_FIRE, AUTH_CRON_FIRE_JWT, PROFILE_OPTIONAL, False, IDEM_GONE_OK, ERROR_ERROR),
    ("cron_create", "POST", "/api/cron/jobs", BODY_CRON_CREATE, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("cron_update", "PUT", "/api/cron/jobs/{job_id}", BODY_CRON_UPDATE, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("cron_delete", "DELETE", "/api/cron/jobs/{job_id}", BODY_CRON_TARGET, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("cron_lifecycle", "POST", "/api/cron/jobs/{job_id}/{action}", BODY_CRON_TARGET, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_install", "POST", "/api/dashboard/agent-plugins/install", BODY_PLUGIN_INSTALL, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_update_all", "POST", "/api/dashboard/agent-plugins/update-all", BODY_PLUGIN_NAMED, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_activate", "POST", "/api/dashboard/agent-plugins/activate", BODY_PLUGIN_NAMED, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_enable", "POST", "/api/dashboard/agent-plugins/{name:path}/enable", BODY_PLUGIN_NAMED, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_disable", "POST", "/api/dashboard/agent-plugins/{name:path}/disable", BODY_PLUGIN_NAMED, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_delete", "DELETE", "/api/dashboard/agent-plugins/{name:path}", BODY_PLUGIN_NAMED, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("plugin_providers", "PUT", "/api/dashboard/plugin-providers", BODY_PLUGIN_PROVIDERS, AUTH_SESSION_EXPLICIT, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("skill_create", "POST", "/api/skills", BODY_SKILL_CREATE, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("skill_install", "POST", "/api/skills/hub/install", BODY_SKILL_INSTALL, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("skill_lock", "PUT", "/api/skills/lock", BODY_SKILL_LOCK, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("messaging_platform_update", "PUT", "/api/messaging/platforms/{platform_id}", BODY_MESSAGING_PLATFORM, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
    ("telegram_onboarding_start", "POST", "/api/messaging/telegram/onboarding/start", BODY_TELEGRAM_START, AUTH_SESSION, PROFILE_OPTIONAL, False, IDEM_NONE, ERROR_DETAIL),
)
CATALOG_BY_KEY = {(r[1], r[2]): r for r in CATALOG}

CRON_UPDATABLE_FIELDS: tuple[str, ...] = (
    "name", "prompt", "schedule", "deliver", "failure_deliver", "skills", "skill", "repeat",
    "enabled", "model", "provider", "base_url", "reasoning_effort", "pinned", "script",
    "monitor_script", "monitor_url", "interpreter", "context_from", "enabled_toolsets",
    "attach_to_session", "workdir", "no_agent", "timezone", "grace_minutes", "catch_up",
    "wrap_response",
)

DETAIL_UNAUTHORIZED = "Unauthorized"
DETAIL_SURFACE_DISABLED = "Route not available on this surface"
DETAIL_PROFILE_UNBOUND = (
    " requires an explicit profile: this backend serves several profiles, so an unnamed "
    "target would act on the wrong profile's data."
)
DETAIL_CONFIG_LOCKED = "config write locked by managed scope"  # normalized
DETAIL_CONFIG_SHAPE = "config must be an object"  # normalized
DETAIL_ENV_KEY = "key is required"  # normalized
DETAIL_ENV_VALUE = "value is required"  # normalized
DETAIL_MUTATION_IDENTITY = "mutation_identity_required"
DETAIL_REVISION_CONFLICT = "revision_conflict"
DETAIL_GENERATION_CONFLICT = "generation_conflict"
DETAIL_CRON_SCHEDULE = "schedule is required"  # normalized (Pydantic)
DETAIL_CRON_INTERNAL = "Cron job field(s) cannot be updated: "
DETAIL_CRON_JOB_NOT_FOUND = "Job not found"
DETAIL_PLUGIN_IDENTIFIER = "Provide an identifier or a catalog_name."
DETAIL_SKILL_IDENTIFIER = "identifier is required"
DETAIL_SKILL_NAME_CONTENT = "name and content are required"  # normalized
DETAIL_SKILL_NOT_FOUND = " not found."
DETAIL_PLATFORM_ID = "platform_id is required"  # normalized
DETAIL_FIRE_INVALID_TOKEN = "invalid fire token"
DETAIL_FIRE_MISSING_JOB = "missing job_id"

# Source-of-truth details asserted from ast (populated in _assert_source_facts below).
DETAIL_REDACTED_WRITE = ""
DETAIL_CLIENT_UPGRADE = ""
MUTATION_REFUSAL_STATUS: dict[str, int] = {}
LEGACY_MASK_PATTERN = ""
ELLIPSIS_MASK_PATTERN = ""
STARS_PATTERN = ""

FACT_KEYS = ("auth", "profile", "target")
ERROR_KINDS = ("unauthorized", "forbidden", "not_found", "bad_request", "conflict",
               "surface_disabled", "fire_invalid", "fire_missing")
STATUS_BY_KIND = {
    "unauthorized": 401, "forbidden": 403, "not_found": 404, "bad_request": 400,
    "conflict": 409, "surface_disabled": 404, "fire_invalid": 401, "fire_missing": 400,
}
BODY_MODEL_FIELDS = {
    "ConfigUpdate": ("config", "profile"),
    "EnvVarUpdate": ("key", "value", "profile", "api_key", "provider_setup"),
    "EnvVarDelete": ("key", "profile"),
    "BulkDeleteSessions": ("ids", "profile"),
    "SessionRename": ("request_id", "expected_revision", "expected_generation", "title",
                      "archived", "hidden", "pinned", "unread", "profile"),
    "CronJobCreate": ("paused", "paused_reason", "prompt", "schedule", "name", "deliver",
                      "repeat", "skills", "model", "provider", "base_url", "script",
                      "context_from", "enabled_toolsets", "workdir", "no_agent", "timezone",
                      "grace_minutes", "catch_up", "wrap_response"),
    "CronJobUpdate": ("updates",),
    "SkillInstallRequest": ("identifier", "profile"),
    "SkillCreate": ("name", "content", "category", "profile"),
    "SkillLock": ("name", "locked", "profile"),
    "_AgentPluginInstallBody": ("identifier", "force", "enable", "catalog_name", "ref"),
    "TelegramOnboardingStart": ("bot_name",),
}


# --------------------------------------------------------------------------- #
# Read real shapes (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _func(path: Path, name: str) -> ast.AST:
    for node in ast.walk(_tree(path)):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"{path.name}: function {name} not found")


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


def _compile_pattern(path: Path, name: str) -> str:
    for node in ast.walk(_tree(path)):
        if not isinstance(node, ast.Assign) or not isinstance(node.value, ast.Call):
            continue
        if not any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            continue
        call = node.value
        if isinstance(call.func, ast.Attribute) and call.func.attr == "compile" and call.args:
            arg = call.args[0]
            if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                return arg.value
    raise AssertionError(f"{path.name}: re.compile assignment {name} not found")


def _literal_call_arg(path: Path, name: str) -> Any:
    for node in ast.walk(_tree(path)):
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if not isinstance(value, ast.Call) or not value.args:
            continue
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return ast.literal_eval(value.args[0])
    raise AssertionError(f"{path.name}: literal call assignment {name} not found")


def _string_constants(node: ast.AST) -> set[str]:
    return {
        c.value for c in ast.walk(node)
        if isinstance(c, ast.Constant) and isinstance(c.value, str)
    }


def _class_fields(name: str) -> tuple[str, ...]:
    for node in _tree(_WEB_MODELS).body:
        if isinstance(node, ast.ClassDef) and node.name == name:
            return tuple(
                stmt.target.id for stmt in node.body
                if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name)
            )
    raise AssertionError(f"web_models: class {name} not found")


def _router_routes(path: Path) -> set[tuple[str, str]]:
    """(METHOD, path) pairs from the route decorators in one router file."""
    out: set[tuple[str, str]] = set()
    for node in ast.walk(_tree(path)):
        if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            continue
        for deco in node.decorator_list:
            if not isinstance(deco, ast.Call) or not deco.args:
                continue
            first = deco.args[0]
            if not isinstance(first, ast.Constant) or not isinstance(first.value, str):
                continue
            func = deco.func
            name = func.attr if isinstance(func, ast.Attribute) else getattr(func, "id", "")
            if name == "api_route":
                if len(deco.args) < 2 or not isinstance(deco.args[1], (ast.List, ast.Tuple)):
                    continue
                methods = ast.literal_eval(deco.args[1])
            elif name in ("get", "post", "put", "delete", "patch"):
                methods = (name.upper(),)
            else:
                continue
            for method in methods:
                out.add((str(method).upper(), first.value))
    return out


def _assert_source_facts() -> None:
    """Import-time drift assertions: hard-coded mirrors must equal the real source."""
    global DETAIL_REDACTED_WRITE, DETAIL_CLIENT_UPGRADE, MUTATION_REFUSAL_STATUS
    global LEGACY_MASK_PATTERN, ELLIPSIS_MASK_PATTERN, STARS_PATTERN

    # Route inventory: every catalog (method, path) must be a real decorated route, except
    # the synthesized lifecycle template which stands for four concrete cron routes.
    real_routes: set[tuple[str, str]] = set()
    for path in (_CONFIG_ENV, _SESSIONS_ROUTER, _CRON_ROUTER, _MESSAGING_ROUTER,
                 _SKILLS_ROUTER, _PLUGINS_ROUTER):
        real_routes |= _router_routes(path)
    for method, path in ((r[1], r[2]) for r in CATALOG if r[0] != "cron_lifecycle"):
        assert (method, path) in real_routes, (method, path)
    for action in ("pause", "resume", "trigger", "cancel"):
        assert ("POST", f"/api/cron/jobs/{{job_id}}/{action}") in real_routes

    # The cron fire webhook is the ONLY write in the public allowlist, and it carries its
    # own JWT (the allowlist is not its security boundary).
    public = _literal_call_arg(_PUBLIC_PATHS, "PUBLIC_API_PATHS")
    assert "/api/cron/fire" in public
    assert not any(route_path in public
                   for op, _, route_path, *_ in CATALOG if op != "cron_fire")

    # The single auth scheme and the surface gate both live in web_server.py.
    server_src = _WEB_SERVER.read_text(encoding="utf-8")
    assert "PUBLIC_API_PATHS" in server_src and "_require_token" in server_src
    assert "_route_on(" in server_src
    # plugin forwarding is the only non-GET registered in web_server_dashboard.py
    assert "add_api_route" in _WEB_SERVER_DASHBOARD.read_text(encoding="utf-8")

    # Destructive routes and explicit-token routes really use the seams we model.
    common_src = _COMMON.read_text(encoding="utf-8")
    assert "def destructive_profile(" in common_src
    sessions_src = _SESSIONS_ROUTER.read_text(encoding="utf-8")
    assert "destructive_profile(body.profile, \"POST /api/sessions/bulk-delete\")" in sessions_src
    assert "destructive_profile(body.profile, \"POST /api/sessions/prune\")" in sessions_src
    assert "destructive_profile(profile, \"DELETE /api/sessions/empty\")" in sessions_src
    plugins_src = _PLUGINS_ROUTER.read_text(encoding="utf-8")
    assert plugins_src.count("_require_token(request)") >= 10
    env_src = _CONFIG_ENV.read_text(encoding="utf-8")
    assert "is_redacted_credential_preview(body.value)" in env_src

    # Profile scope: unknown -> 404, invalid name -> 400.
    prof_src = _PROFILES_SERVER.read_text(encoding="utf-8")
    assert "Profile '{name}' does not exist." in prof_src
    assert "status_code=404" in prof_src and "status_code=400" in prof_src

    # Details from the real source.
    DETAIL_REDACTED_WRITE = _assign_literal(_COMMON, "REDACTED_CREDENTIAL_WRITE_DETAIL")
    DETAIL_CLIENT_UPGRADE = _assign_literal(_SESSIONS_SERVER, "CLIENT_UPGRADE_REQUIRED")
    MUTATION_REFUSAL_STATUS = dict(_assign_literal(_SESSIONS_SERVER, "_MUTATION_REFUSAL_STATUS"))
    assert MUTATION_REFUSAL_STATUS == {
        "permission_denied": 403, "profile_mismatch": 403, "not_found": 404,
        "invalid_params": 400, "runtime_draining": 503, "storage_unavailable": 503,
    }
    assert DETAIL_REDACTED_WRITE == (
        "Refusing to save a redacted credential preview; re-enter the full secret to replace it."
    )
    assert DETAIL_CLIENT_UPGRADE.startswith("client_upgrade_required:")
    assert "does not exist." in prof_src

    # Cron validation details + update allowlist.
    cron_details = _string_constants(_func(_CRON_SERVER, "_create_cron_job_sync"))
    cron_details |= _string_constants(_func(_CRON_SERVER, "_validate_dashboard_cron_effective_job"))
    cron_details |= _string_constants(_func(_CRON_ROUTER, "_normalize_dashboard_cron_updates"))
    assert DETAIL_CRON_REPEAT_SOURCE in cron_details
    assert DETAIL_CRON_NO_AGENT_SCRIPT_SOURCE in cron_details
    assert DETAIL_CRON_AGENT_EMPTY_SOURCE in cron_details
    assert DETAIL_CRON_INTERNAL in cron_details
    cron_fields = set(_literal_call_arg(_CRON_ROUTER, "_DASHBOARD_UPDATABLE_FIELDS"))
    assert cron_fields == set(CRON_UPDATABLE_FIELDS)
    assert len(CRON_UPDATABLE_FIELDS) == len(cron_fields)

    # Cron fire webhook's own error body shape + details.
    fire_details = _string_constants(_func(_CRON_ROUTER, "cron_fire_webhook"))
    assert DETAIL_FIRE_INVALID_TOKEN in fire_details
    assert DETAIL_FIRE_MISSING_JOB in fire_details
    assert "invalid fire token" in fire_details

    # Plugin install identifier/catalog-name refusal.
    install_details = _string_constants(_func(_PLUGINS_ROUTER, "post_agent_plugin_install"))
    assert DETAIL_PLUGIN_IDENTIFIER in install_details

    # Skill install identifier refusal.
    skill_details = _string_constants(_func(_SKILLS_ROUTER, "install_skill_hub"))
    assert DETAIL_SKILL_IDENTIFIER in skill_details

    # Session bulk-delete size cap + mutation identity detail.
    bulk_details = _string_constants(_func(_SESSIONS_ROUTER, "bulk_delete_sessions_endpoint"))
    assert "ids must contain at most 500 entries" in bulk_details
    assert DETAIL_MUTATION_IDENTITY in _string_constants(_func(_SESSIONS_SERVER, "_mutate_session_request"))
    assert any(isinstance(c, ast.Name) and c.id == "CLIENT_UPGRADE_REQUIRED"
               for c in ast.walk(_func(_SESSIONS_SERVER, "_mutate_session_request")))

    # Body model shapes.
    for name, fields in BODY_MODEL_FIELDS.items():
        assert _class_fields(name) == fields, name

    # Redaction shapes refused on writes.
    DETAIL_REDACTED_WRITE = _assign_literal(_COMMON, "REDACTED_CREDENTIAL_WRITE_DETAIL")
    LEGACY_MASK_PATTERN = _compile_pattern(_COMMON, "_LEGACY_MASK_RE")
    ELLIPSIS_MASK_PATTERN = _compile_pattern(_CREDENTIAL_VALUES, "_ELLIPSIS_MASK_RE")
    STARS_PATTERN = _compile_pattern(_CREDENTIAL_VALUES, "_STARS_RE")
    assert LEGACY_MASK_PATTERN == r".{4}\.\.\..{4}"
    assert ELLIPSIS_MASK_PATTERN == r"\S{0,8}(?:\.\.\.|…)(?:\S{4})?"
    assert STARS_PATTERN == r"\*{3,}\S{0,4}"
    assert _compile_pattern(_CREDENTIAL_VALUES, "_ENV_REF_RE") == r"\$\{[^}]+\}"

    # The destructive-profile message constant is a source f-string; assert its tail.
    destruct_fn = _func(_COMMON, "destructive_profile")
    assert any(
        isinstance(c, ast.Constant) and isinstance(c.value, str)
        and "requires an explicit profile" in c.value
        for c in ast.walk(destruct_fn)
    )
    assert DETAIL_PROFILE_UNBOUND.startswith(" requires an explicit profile:")


DETAIL_CRON_REPEAT_SOURCE = "repeat must be a positive integer"
DETAIL_CRON_NO_AGENT_SCRIPT_SOURCE = "no_agent=True requires a script"
DETAIL_CRON_AGENT_EMPTY_SOURCE = "agent cron jobs require a prompt, skill, or script"

_assert_source_facts()

# Compiled from the source-read patterns (never from hand-written literals).
_LEGACY_MASK_RE = re.compile(LEGACY_MASK_PATTERN)
_ELLIPSIS_MASK_RE = re.compile(ELLIPSIS_MASK_PATTERN)
_STARS_RE = re.compile(STARS_PATTERN)
_ENV_REF_RE = re.compile(_compile_pattern(_CREDENTIAL_VALUES, "_ENV_REF_RE"))


# --------------------------------------------------------------------------- #
# Pure mirrors (all values injected)
# --------------------------------------------------------------------------- #

class _Refusal(Exception):
    def __init__(self, kind: str, detail: str = "") -> None:
        super().__init__(detail or kind)
        self.kind = kind
        self.detail = detail


def _authorized(auth: dict, tier: str) -> bool:
    if tier == AUTH_CRON_FIRE_JWT:
        return bool(auth.get("fire_jwt_valid", False))
    if tier in (AUTH_SESSION, AUTH_SESSION_EXPLICIT):
        if auth.get("native_principal") or auth.get("hosted_authenticated"):
            return True
        if auth.get("auth_gate"):
            return bool(auth.get("gate_session", False))
        return bool(auth.get("session_token", False))
    return False


def _resolved_profile(profile: dict) -> str:
    body = str(profile.get("body") or "").strip()
    return body or str(profile.get("query") or "").strip()


def _is_marker_word(candidate: str) -> bool:
    low = candidate.lower()
    return (low in ("[redacted]", "<redacted>", "(redacted)", "redacted")
            or low.startswith("«redacted") or low.startswith("[redacted"))


def _is_redacted_credential_value(value: Any) -> bool:
    if not isinstance(value, str):
        return False
    candidate = value.strip().strip("\"'")
    for scheme in ("bearer ", "basic ", "token ", "digest "):
        if candidate.lower().startswith(scheme):
            candidate = candidate[len(scheme):].lstrip()
            break
    if not candidate or _ENV_REF_RE.fullmatch(candidate):
        return False
    if _is_marker_word(candidate):
        return True
    return all(
        _is_marker_word(tok) or bool(_STARS_RE.fullmatch(tok)) or bool(_ELLIPSIS_MASK_RE.fullmatch(tok))
        for tok in candidate.split()
    )


def _is_redacted_credential_preview(value: Any) -> bool:
    text = str(value or "")
    if not text:
        return False
    if text.startswith("«redacted") or text == "***":
        return True
    return _LEGACY_MASK_RE.fullmatch(text) is not None


def _holds_redacted(value: Any, key: str) -> bool:
    if isinstance(value, dict):
        return any(_holds_redacted(v, str(k)) for k, v in value.items())
    if isinstance(value, list):
        return any(_holds_redacted(v, key) for v in value)
    return isinstance(value, str) and _is_secret_config_key(key) and _is_redacted_credential_value(value)


def _is_secret_config_key(key: str) -> bool:
    # Same predicate as `hermes_cli.config._is_secret_config_key` / the Rust
    # `gateway_boot::is_secret_config_key` (asserted against the source in
    # `gen_gateway_rest_fixtures.py`; the exact lists are not re-derived here).
    exact = {
        "api_key", "apikey", "key", "token", "access_token", "refresh_token", "id_token",
        "secret", "client_secret", "password", "passwd", "authorization", "private_key",
        "bearer", "jwt",
    }
    suffixes = ("_api_key", "_token", "_secret", "_password", "_key", "_access_key")
    non_secret = ("_url", "_host", "_user", "_id", "_domain", "_scheme")
    leaf = key.rsplit(".", 1)[-1].lower().replace("-", "_")
    if leaf.endswith(non_secret):
        return False
    return leaf in exact or leaf.endswith(suffixes)


def _required_text(body: dict, key: str, detail: str) -> str:
    text = str(body.get(key) or "").strip()
    if not text:
        raise _Refusal("bad_request", detail)
    return text


def _nonempty_text(value: Any) -> bool:
    if isinstance(value, bool):
        return True
    if isinstance(value, (int, float)):
        return True
    return isinstance(value, str) and bool(value.strip())


def _match_route(method: str, path: str) -> tuple[dict, dict[str, str]] | None:
    method = method.upper()
    for row in CATALOG:
        op, rm, rp = row[0], row[1], row[2]
        if rm == method and rp == path:
            return (_row(row), {})
    wanted = path.split("/")
    for row in CATALOG:
        op, rm, rp = row[0], row[1], row[2]
        if rm != method:
            continue
        template = rp.split("/")
        has_path = any(t.startswith("{") and t.endswith("}") and ":path}" in t for t in template)
        if (has_path and len(wanted) < len(template)) or (not has_path and len(template) != len(wanted)):
            continue
        params: dict[str, str] = {}
        ok = True
        for i, (t, w) in enumerate(zip(template, wanted)):
            if t.startswith("{") and t.endswith("}"):
                raw = t[1:-1]
                name, _, converter = raw.partition(":")
                if converter == "path":
                    params.setdefault(name, "/".join(wanted[i:]))
                    ok = True
                    break
                params.setdefault(name, w)
            elif t != w:
                ok = False
                break
        if ok:
            return (_row(row), params)
    return None


def _row(row: tuple) -> dict:
    op, method, path, body, auth, profile, secret, idempotency, error_body = row
    return {
        "id": op, "method": method, "path": path, "body": body, "auth": auth,
        "profile": profile, "secret_guard": secret, "idempotency": idempotency,
        "error_body": error_body,
    }


def _validate_body(route: dict, request: dict, facts: dict, params: dict[str, str]) -> None:
    body = request["body"] if isinstance(request["body"], dict) else {}
    kind = route["body"]
    if kind == BODY_CONFIG_SET:
        config = body.get("config")
        if not isinstance(config, dict):
            raise _Refusal("bad_request", DETAIL_CONFIG_SHAPE)
        if facts["target"].get("config_locked"):
            raise _Refusal("forbidden", DETAIL_CONFIG_LOCKED)
        if route["secret_guard"] and any(_holds_redacted(v, str(k)) for k, v in config.items()):
            raise _Refusal("bad_request", DETAIL_REDACTED_WRITE)
    elif kind == BODY_ENV_SET:
        _required_text(body, "key", DETAIL_ENV_KEY)
        value = str(body.get("value") or "")
        if not value:
            raise _Refusal("bad_request", DETAIL_ENV_VALUE)
        if route["secret_guard"] and _is_redacted_credential_preview(value):
            raise _Refusal("bad_request", DETAIL_REDACTED_WRITE)
    elif kind in (BODY_ENV_UNSET, BODY_ENV_REVEAL):
        _required_text(body, "key", DETAIL_ENV_KEY)
    elif kind == BODY_SESSION_MUTATE:
        rid = str(body.get("request_id") or "")
        rev = body.get("expected_revision")
        gen = body.get("expected_generation")
        if not rid and rev is None and gen is None:
            raise _Refusal("conflict", DETAIL_CLIENT_UPGRADE)
        if not rid or rev is None:
            raise _Refusal("conflict", DETAIL_MUTATION_IDENTITY)
        if isinstance(rev, int) and not isinstance(rev, bool) and rev != facts["target"]["revision"]:
            raise _Refusal("conflict", DETAIL_REVISION_CONFLICT)
        if gen is not None and isinstance(gen, int) and not isinstance(gen, bool) and gen != facts["target"]["generation"]:
            raise _Refusal("conflict", DETAIL_GENERATION_CONFLICT)
    elif kind == BODY_SESSION_BULK_DELETE:
        ids = body.get("ids")
        if isinstance(ids, list) and len(ids) > 500:
            raise _Refusal("bad_request", "ids must contain at most 500 entries")
    elif kind == BODY_SESSION_PRUNE:
        pass  # empty-store prune is a successful no-op
    elif kind == BODY_CRON_CREATE:
        _required_text(body, "schedule", DETAIL_CRON_SCHEDULE)
        repeat = body.get("repeat")
        if isinstance(repeat, int) and not isinstance(repeat, bool) and repeat < 1:
            raise _Refusal("bad_request", DETAIL_CRON_REPEAT_SOURCE)
        no_agent = bool(body.get("no_agent"))
        script = _nonempty_text(body.get("script"))
        prompt = _nonempty_text(body.get("prompt"))
        skills = _nonempty_text(body.get("skills")) or _nonempty_text(body.get("skill"))
        if no_agent:
            if not script:
                raise _Refusal("bad_request", DETAIL_CRON_NO_AGENT_SCRIPT_SOURCE)
        elif not (prompt or skills or script):
            raise _Refusal("bad_request", DETAIL_CRON_AGENT_EMPTY_SOURCE)
    elif kind == BODY_CRON_UPDATE:
        updates = body.get("updates")
        if not isinstance(updates, dict):
            raise _Refusal("bad_request", "updates must be an object")
        internal = sorted(set(updates) - set(CRON_UPDATABLE_FIELDS))
        if internal:
            raise _Refusal("bad_request", DETAIL_CRON_INTERNAL + ", ".join(internal))
    elif kind == BODY_CRON_FIRE:
        _required_text(body, "job_id", DETAIL_FIRE_MISSING_JOB)
    elif kind == BODY_PLUGIN_INSTALL:
        if not str(body.get("identifier") or "").strip() and not str(body.get("catalog_name") or "").strip():
            raise _Refusal("bad_request", DETAIL_PLUGIN_IDENTIFIER)
    elif kind == BODY_SKILL_CREATE:
        _required_text(body, "name", DETAIL_SKILL_NAME_CONTENT)
        _required_text(body, "content", DETAIL_SKILL_NAME_CONTENT)
    elif kind == BODY_SKILL_INSTALL:
        _required_text(body, "identifier", DETAIL_SKILL_IDENTIFIER)
    elif kind == BODY_SKILL_LOCK:
        _required_text(body, "name", DETAIL_SKILL_NAME_CONTENT)
    elif kind == BODY_MESSAGING_PLATFORM:
        if not params.get("platform_id"):
            raise _Refusal("bad_request", DETAIL_PLATFORM_ID)
    elif kind in (BODY_CRON_TARGET, BODY_PLUGIN_NAMED, BODY_PLUGIN_PROVIDERS, BODY_TELEGRAM_START):
        pass
    else:
        raise AssertionError(f"unhandled body kind {kind}")


def _mirror_decide(facts: dict, request: dict) -> dict:
    """Table lookup, typed refusals and typed verdicts, mirroring the Rust core."""
    matched = _match_route(request["method"], request["path"])
    if matched is None:
        raise _Refusal("not_found", f"No such API endpoint: {request['method']} {request['path']}")
    route, params = matched

    if not facts["auth"].get("surface_enabled", False):
        raise _Refusal("not_found", DETAIL_SURFACE_DISABLED)

    if not _authorized(facts["auth"], route["auth"]):
        if route["error_body"] == ERROR_ERROR:
            raise _Refusal("fire_invalid", DETAIL_FIRE_INVALID_TOKEN)
        raise _Refusal("unauthorized", DETAIL_UNAUTHORIZED)

    resolved = _resolved_profile(facts["profile"])
    if route["profile"] == PROFILE_EXPLICIT and not resolved and facts["profile"].get("multiplex"):
        raise _Refusal("bad_request", route["path"] + DETAIL_PROFILE_UNBOUND)
    if resolved and resolved not in facts["profile"].get("known", []):
        raise _Refusal("not_found", f"Profile '{resolved}' does not exist.")

    _validate_body(route, request, facts, params)

    target = facts["target"]
    refusal = str(target.get("refusal") or "")
    if refusal:
        absent = route["id"] == "session_delete" and not target.get("exists") and refusal == "not_found"
        if not absent:
            status = MUTATION_REFUSAL_STATUS.get(refusal, 409)
            kind = {401: "unauthorized", 403: "forbidden", 404: "not_found", 400: "bad_request"}.get(status, "conflict")
            raise _Refusal(kind, refusal)

    needs_target = route["body"] in (BODY_CRON_UPDATE, BODY_CRON_TARGET, BODY_SKILL_LOCK)
    if needs_target and not target.get("exists"):
        detail = (f"'{params.get('name', '')}'{DETAIL_SKILL_NOT_FOUND}"
                  if route["body"] == BODY_SKILL_LOCK else DETAIL_CRON_JOB_NOT_FOUND)
        raise _Refusal("not_found", detail)

    if route["idempotency"] == IDEM_ALREADY_ABSENT and not target.get("exists"):
        return {"ok": True, "already_absent": True}
    if route["idempotency"] == IDEM_MUTATION_IDENTITY:
        return {"ok": True, "revision": int(target["revision"]) + 1,
                "generation": int(target["generation"])}
    if route["idempotency"] == IDEM_GONE_OK and not target.get("exists"):
        job_id = params.get("job_id") or str(request["body"].get("job_id") or "")
        return {"status": "gone", "job_id": job_id}
    if route["id"] == "session_bulk_delete":
        return {"ok": True, "deleted": max(0, int(target["revision"])),
                "skipped_active": list(request["body"].get("skipped_active") or [])}
    if route["id"] == "telegram_onboarding_start":
        name = str(request["body"].get("bot_name") or "").strip() or "Hermes Agent"
        return {"ok": True, "bot_name": name}
    return {"ok": True}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(*, token: bool = True, surface: bool = True, known: tuple[str, ...] = ("default",),
           multiplex: bool = False, query: str = "", body_profile: str = "",
           gate: bool = False, gate_session: bool = False, native: bool = False,
           hosted: bool = False, fire: bool = False, exists: bool = True,
           revision: int = 3, generation: int = 1, config_locked: bool = False,
           refusal: str = "") -> dict:
    return {
        "auth": {
            "session_token": token, "native_principal": native,
            "hosted_authenticated": hosted, "auth_gate": gate,
            "gate_session": gate_session, "fire_jwt_valid": fire,
            "surface_enabled": surface,
        },
        "profile": {
            "query": query, "body": body_profile, "multiplex": multiplex,
            "known": list(known),
        },
        "target": {
            "exists": exists, "revision": revision, "generation": generation,
            "config_locked": config_locked, "refusal": refusal,
        },
    }


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(name: str, request: dict, fact: dict, kind: str | None = None) -> None:
        expected_kind = kind
        try:
            body = _mirror_decide(fact, request)
            status = 200
            if expected_kind is None:
                expected_kind = "ok"
        except _Refusal as refusal:
            status = STATUS_BY_KIND[refusal.kind]
            matched = _match_route(request["method"], request["path"])
            key = "error" if matched and matched[0]["error_body"] == ERROR_ERROR else "detail"
            body = {key: refusal.detail}
            if expected_kind is None:
                expected_kind = refusal.kind
        case = {
            "kind": expected_kind, "name": name, "request": request,
            "input": fact, "expected": {"status": status, "body": body},
        }
        assert set(case["input"]) == set(FACT_KEYS)
        assert set(case["expected"]) == {"status", "body"}
        cases.append(case)

    def fire_req(job: str = "j-1") -> dict:
        return {"method": "POST", "path": "/api/cron/fire", "body": {"job_id": job}}

    # ── authorization matrix (6) ────────────────────────────────────────────────
    add("auth_token_ok", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts())
    add("auth_missing_token_refused", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(token=False), "unauthorized")
    add("auth_gate_needs_session", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(token=False, gate=True), "unauthorized")
    add("auth_gate_session_ok", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(token=False, gate=True, gate_session=True))
    add("auth_native_principal_ok", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(token=False, native=True))
    add("auth_explicit_token_route_refused", {"method": "POST", "path": "/api/env/reveal", "body": {"key": "OPENAI_API_KEY"}}, _facts(token=False), "unauthorized")

    # ── surface + unknown routes (2) ────────────────────────────────────────────
    add("surface_disabled_404", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(surface=False), "surface_disabled")
    add("unknown_route_404", {"method": "POST", "path": "/api/nope", "body": {}}, _facts(), "not_found")

    # ── profile binding (5) ─────────────────────────────────────────────────────
    add("profile_unbound_multiplex_refused", {"method": "POST", "path": "/api/sessions/bulk-delete", "body": {"ids": ["a"]}}, _facts(multiplex=True), "bad_request")
    add("profile_bound_query_ok", {"method": "POST", "path": "/api/sessions/bulk-delete", "body": {"ids": ["a"]}}, _facts(multiplex=True, query="default"))
    add("profile_body_wins", {"method": "POST", "path": "/api/sessions/prune", "body": {"profile": "default"}}, _facts(multiplex=True, query="other", body_profile="default"))
    add("profile_unknown_404", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(query="ghost"), "not_found")
    add("profile_optional_unbound_ok", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(multiplex=True))

    # ── body validation (10) ────────────────────────────────────────────────────
    add("config_locked_403", {"method": "PUT", "path": "/api/config", "body": {"config": {}}}, _facts(config_locked=True), "forbidden")
    add("config_bad_shape_400", {"method": "PUT", "path": "/api/config", "body": {"config": []}}, _facts(), "bad_request")
    add("config_redacted_secret_refused", {"method": "PUT", "path": "/api/config", "body": {"config": {"api_key": "sk-pro...WXYZ"}}}, _facts(), "bad_request")
    add("env_redacted_preview_refused", {"method": "PUT", "path": "/api/env", "body": {"key": "OPENAI_API_KEY", "value": "sk-p...7890"}}, _facts(), "bad_request")
    add("env_set_ok", {"method": "PUT", "path": "/api/env", "body": {"key": "OPENAI_API_KEY", "value": "sk-live-abcdefgh"}}, _facts())
    add("session_mutation_identity_required", {"method": "PATCH", "path": "/api/sessions/s-1", "body": {"title": "x"}}, _facts(), "conflict")
    add("session_revision_conflict", {"method": "PATCH", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 99, "title": "x"}}, _facts(), "conflict")
    add("cron_create_missing_schedule", {"method": "POST", "path": "/api/cron/jobs", "body": {"prompt": "hi"}}, _facts(), "bad_request")
    add("cron_update_internal_field_refused", {"method": "PUT", "path": "/api/cron/jobs/j-1", "body": {"updates": {"next_run_at": 1}}}, _facts(), "bad_request")
    add("plugin_install_needs_identifier", {"method": "POST", "path": "/api/dashboard/agent-plugins/install", "body": {}}, _facts(), "bad_request")

    # ── success verdict shapes (7) ──────────────────────────────────────────────
    add("session_rename_ok", {"method": "PATCH", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3, "title": "new"}}, _facts())
    add("session_delete_ok", {"method": "DELETE", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3}}, _facts())
    add("bulk_delete_ok", {"method": "POST", "path": "/api/sessions/bulk-delete", "body": {"ids": ["a", "b"], "skipped_active": ["s"]}}, _facts(query="default"))
    add("cron_create_ok", {"method": "POST", "path": "/api/cron/jobs", "body": {"schedule": "0 9 * * *", "prompt": "hi"}}, _facts())
    add("plugin_install_ok", {"method": "POST", "path": "/api/dashboard/agent-plugins/install", "body": {"identifier": "foo"}}, _facts())
    add("skill_create_ok", {"method": "POST", "path": "/api/skills", "body": {"name": "s", "content": "x"}}, _facts())
    add("telegram_start_defaults_name", {"method": "POST", "path": "/api/messaging/telegram/onboarding/start", "body": {}}, _facts())

    # ── idempotency + authority (7) ─────────────────────────────────────────────
    add("session_delete_already_absent", {"method": "DELETE", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3}}, _facts(exists=False), "ok")
    add("session_delete_absent_but_refused_404", {"method": "DELETE", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3}}, _facts(exists=True, refusal="not_found"), "not_found")
    add("session_permission_denied_403", {"method": "DELETE", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3}}, _facts(refusal="permission_denied"), "forbidden")
    add("session_profile_mismatch_403", {"method": "DELETE", "path": "/api/sessions/s-1", "body": {"request_id": "r1", "expected_revision": 3}}, _facts(refusal="profile_mismatch"), "forbidden")
    add("cron_delete_missing_job_404", {"method": "DELETE", "path": "/api/cron/jobs/j-1", "body": {}}, _facts(exists=False), "not_found")
    add("cron_fire_invalid_jwt", fire_req(), _facts(token=True, fire=False), "fire_invalid")
    add("cron_fire_missing_job_id", {"method": "POST", "path": "/api/cron/fire", "body": {}}, _facts(fire=True), "fire_missing")
    add("cron_fire_gone_ok", fire_req(), _facts(token=False, fire=True, exists=False), "ok")
    add("cron_fire_forward_ok", fire_req(), _facts(token=False, fire=True), "ok")

    assert len({case["name"] for case in cases}) == len(cases)
    return cases


def _schema() -> dict:
    return {
        "note": (
            "All values injected (no clock/env/config/db/fs/socket/thread/token grant). "
            "Route inventory, body shapes, details and redaction shapes read with ast from "
            "hermes_cli/web_routers/{config_env,sessions,cron,messaging,skills,dashboard_ui}.py, "
            "hermes_cli/{web_models,web_server,web_server_dashboard,web_server_profiles,"
            "web_server_sessions,web_server_cron,config_credential_values}.py, "
            "hermes_cli/web_routers/_common.py and hermes_cli/dashboard_auth/public_paths.py."
        ),
        "catalog": [
            {"id": r[0], "method": r[1], "path": r[2], "body": r[3], "auth": r[4],
             "profile": r[5], "secret_guard": r[6], "idempotency": r[7], "error_body": r[8]}
            for r in CATALOG
        ],
        "fact_keys": list(FACT_KEYS),
        "error_kinds": list(ERROR_KINDS),
        "status_by_kind": dict(STATUS_BY_KIND),
        "cron_updatable_fields": list(CRON_UPDATABLE_FIELDS),
        "body_model_fields": {k: list(v) for k, v in BODY_MODEL_FIELDS.items()},
        "public_api_write_paths": ["/api/cron/fire"],
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    cases = _cases()
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
