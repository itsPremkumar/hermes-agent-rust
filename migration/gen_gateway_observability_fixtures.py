"""Record deterministic OBSERVABILITY / HEALTH / LOGGING pure decisions.

Every decision below is a verbatim mirror of a real Python fact-derivation, read with
:mod:`ast` from the pinned sources (no import, no service, no clock, filesystem, config,
DB, socket or thread is touched):

* ``hermes_cli/web_routers/status.py`` — ``get_health`` (the ok/version/displayVersion/
  commit/auth_required payload), ``_resolve_gateway_status`` (the gateway_running /
  gateway_state derivation ladder), ``_project_gateway_platforms`` / ``_public_platform_entry``
  / ``_status_platform_key_allowed`` (public platform projection and writer-identity stripping).
* ``gateway/status.py`` — ``retained_gateway_state`` / ``WATCHDOG_EXIT_REASONS`` /
  ``normalize_updated_at`` / ``runtime_status_is_stale`` / ``GatewayLiveness`` and
  ``StormInfo`` / ``record_start_and_check_storm`` (metric sampling / storm backoff).
* ``hermes_cli/doctor_report.py`` — ``check_bool`` / ``Finding.merge`` / ``ensure_dir`` /
  ``warn_on_error`` (doctor check verdicts).
* ``hermes_logging.py`` — ``canonical_logger_name`` / ``COMPONENT_PREFIXES`` /
  ``_NOISY_LOGGERS`` / ``_RedactingStdio`` / ``redact_detached_stdio`` and
  ``agent/redact.py::redact_sensitive_text`` (log record redaction).
* ``hermes_cli/logs.py`` — ``_LEVEL_ORDER`` / ``_matches_filters`` (level gating).
* ``gateway/warning_notifications.py`` — ``is_warning_status`` / ``is_diagnostic_notice`` /
  ``diagnostic_turn_muted`` / ``present_notification`` / ``warning_notifications_enabled``
  and ``gateway/run_notifications.py`` (``notice_delivery`` warning-vs-private routing).
* ``scripts/ci/prompt_surface.py`` — ``_signed`` / ``_tok`` / ``summarize`` /
  ``CHARS_PER_TOKEN`` (implementation-version observability / snapshot stamping).

Field lists are read with :mod:`ast`; every case input is an injected fact bundle with the
exact ``FACT_KEYS`` shape and every ``expected`` value is a pure mirror's result. Rust replay:
``rust/hermes_backend/tests/gateway_observability_parity.rs``. Freshness guard:
``migration/test_gateway_observability_parity.py``.

Invariants from the root AGENTS.md: no secrets in logs (the redaction verdict NEVER carries
a raw message when a secret is present), implementation-version observability (commit/code
stamps and attachability), canary thresholds and deterministic ordering. No change-detector
assertions: every recorded verdict is recomputed from injected facts.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_observability_fixtures.py
"""

from __future__ import annotations

import ast
import json
import math
import re
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_WEB_STATUS = _REPO / "hermes_cli" / "web_routers" / "status.py"
_GATEWAY_STATUS = _REPO / "gateway" / "status.py"
_DOCTOR_REPORT = _REPO / "hermes_cli" / "doctor_report.py"
_LOGGING = _REPO / "hermes_logging.py"
_REDACT = _REPO / "agent" / "redact.py"
_LOGS = _REPO / "hermes_cli" / "logs.py"
_WARN_NOTIFY = _REPO / "gateway" / "warning_notifications.py"
_RUN_NOTIFY = _REPO / "gateway" / "run_notifications.py"
_PROMPT_SURFACE = _REPO / "scripts" / "ci" / "prompt_surface.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_observability.json"

KINDS = ("health", "gateway_state", "doctor", "log_record", "alert", "metric")

# Hard-coded mirrors of ast-read source shapes. Import-time asserts below fail generation
# if any of them drifts from the real pinned source.
HEALTH_FIELDS = ("ok", "version", "displayVersion", "commit", "auth_required")
GATEWAY_STATUS_FIELDS = (
    "runtime", "gateway_running", "gateway_pid", "gateway_state", "gateway_platforms",
    "gateway_exit_reason", "gateway_updated_at", "gateway_heartbeat_stale_s",
    "gateway_shared_with",
)
PRIVATE_PLATFORM_KEYS = ("writer_pid", "writer_start_time")
PROFILE_PLATFORM_KEY_PATTERN = r"^[a-z0-9][a-z0-9_-]{0,63}:[a-z0-9][a-z0-9_-]{0,63}$"
WATCHDOG_EXIT_REASONS = ("loop_liveness_watchdog", "shutdown_watchdog")
EPOCH_MIN_PLAUSIBLE = 946684800.0
STORM_INFO_FIELDS = ("count", "window_s", "backoff_s")
STORM_MAX_STARTS = 5
STORM_WINDOW_S = 120.0
STORM_BACKOFF_CAP_S = 300.0
FINDING_FIELDS = ("issues", "manual_issues", "fixed")
LEVEL_ORDER = {"DEBUG": 0, "INFO": 1, "WARNING": 2, "ERROR": 3, "CRITICAL": 4}
COMPONENT_PREFIXES = {
    "gateway": ("gateway", "hermes_plugins", "plugins.platforms", "agent.memory_caller_scope"),
    "agent": ("agent", "run_agent", "model_tools", "batch_runner"),
    "tools": ("tools",),
    "cli": ("hermes_cli", "cli"),
    "cron": ("cron",),
    "gui": ("hermes_cli.web_server", "hermes_cli.pty_bridge", "hermes_cli.desktop", "tui_gateway", "uvicorn"),
}
NOISY_LOGGERS = (
    "openai", "openai._base_client", "httpx", "httpx2", "httpcore", "asyncio", "hpack",
    "hpack.hpack", "grpc", "modal", "urllib3", "urllib3.connectionpool", "websockets",
    "charset_normalizer", "markdown_it",
)
SECRET_FIELD_NAMES = (
    "api_key", "token", "password", "secret", "authorization", "access_token", "credential",
)
DIAGNOSTIC_LEVELS = ("warn", "error")
CREDITS_PREFIX = "credits."
NOTICE_DELIVERY_CHOICES = ("public", "private")
CHARS_PER_TOKEN = 4
SURFACE_LINE_LIMIT = 80
SURFACE_CHAR_LIMIT = 30_000

# The single injected-fact shape; Python defaults fill any omitted key and the Rust
# `ObservabilityFacts::from_value` must expose exactly this set.
FACT_KEYS: tuple[str, ...] = (
    # health / version stamp
    "base_version", "display_version", "commit", "boot_commit", "code_sha", "code_version",
    "auth_required",
    # gateway_state derivation
    "gateway_running", "local_state", "desired_state", "exit_reason", "watchdog_exit",
    "updated_at", "now_epoch", "served_profiles", "runtime_stale", "heartbeat_age_s",
    "remote_health", "config_loaded", "configured_platforms", "runtime_platforms",
    # doctor verdicts
    "cond", "fail", "path_exists", "should_fix", "error_text", "on_error_mode",
    "prior_issues", "prior_manual", "prior_fixed",
    # log_record redaction and level gating
    "level", "min_level", "logger_name", "component_prefixes", "noisy_logger", "message",
    "has_secret", "secret_key", "user_content", "detached_stdio",
    # alert routing
    "event_type", "diagnostic_marker", "notice_level", "notice_key", "internal",
    "notification_category", "suppress_warnings", "notice_delivery", "has_user_id",
    "private_send_ok",
    # metric sampling / canary thresholds
    "sample_every_s", "now", "sampled_at", "deadline", "metric_value", "canary_threshold",
    "start_count", "storm_window_s", "max_starts", "backoff_cap_s",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "health": ("kind", "ok", "version", "display_version", "commit", "auth_required",
               "attachable", "stamp_complete"),
    "gateway_state": ("kind", "gateway_running", "gateway_state", "gateway_exit_reason",
                      "gateway_updated_at", "gateway_platforms", "gateway_heartbeat_stale_s",
                      "gateway_shared_with", "state_source"),
    "doctor": ("kind", "check_status", "dir_status", "issues_count", "manual_count",
               "fixed_count", "swallowed", "emitted"),
    "log_record": ("kind", "level_ok", "admitted", "redacted", "safe_message", "component",
                   "public_safe"),
    "alert": ("kind", "is_warning_status", "is_diagnostic_notice", "warnings_enabled",
              "route", "muted", "presented", "diagnostic_metadata"),
    "metric": ("kind", "sample_due", "canary_exceeded", "storm", "backoff_s", "seen_count",
               "window_s", "band"),
}

_PLATFORM_RE = re.compile(PROFILE_PLATFORM_KEY_PATTERN)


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


def _dict_keys(d: ast.Dict) -> list[str]:
    out: list[str] = []
    for key, value in zip(d.keys, d.values):
        if isinstance(key, ast.Constant) and isinstance(key.value, str):
            out.append(key.value)
        elif key is None:
            for sub in ast.walk(value):
                if isinstance(sub, ast.Dict):
                    out.extend(
                        k.value for k in sub.keys
                        if isinstance(k, ast.Constant) and isinstance(k.value, str)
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
        if any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return ast.literal_eval(value)
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    for node in ast.walk(_tree(path)):
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ):
            call = node.value
            if isinstance(call, ast.Call) and isinstance(call.func, ast.Name) \
                    and call.func.id == "frozenset" and call.args:
                return tuple(ast.literal_eval(call.args[0]))
    raise AssertionError(f"{path.name}: frozenset assignment {name} not found")


def _class_fields(path: Path, class_name: str) -> tuple[str, ...]:
    for node in _tree(path).body:
        if isinstance(node, ast.ClassDef) and node.name == class_name:
            fields: list[str] = []
            for stmt in node.body:
                if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
                    fields.append(stmt.target.id)
                elif isinstance(stmt, ast.Assign):
                    for t in stmt.targets:
                        if isinstance(t, ast.Name):
                            fields.append(t.id)
            return tuple(fields)
    raise AssertionError(f"{path.name}: class {class_name} not found")


def _module_re_pattern(path: Path, name: str) -> str:
    for node in _tree(path).body:
        if not isinstance(node, ast.Assign) or not isinstance(node.value, ast.Call):
            continue
        if not any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            continue
        call = node.value
        if isinstance(call.func, ast.Attribute) and call.func.attr == "compile" and call.args:
            pattern = call.args[0]
            if isinstance(pattern, ast.Constant) and isinstance(pattern.value, str):
                return pattern.value
    raise AssertionError(f"{path.name}: re.compile assignment {name} not found")


def _kw_defaults(path: Path, name: str) -> dict[str, Any]:
    fn = _func(path, name)
    out: dict[str, Any] = {}
    positional = fn.args.args
    defaults = fn.args.defaults
    for arg, default in zip(positional[-len(defaults):] if defaults else [], defaults):
        out[arg.arg] = ast.literal_eval(default)
    for arg, default in zip(fn.args.kwonlyargs, fn.args.kw_defaults):
        if default is not None:
            out[arg.arg] = ast.literal_eval(default)
    return out


def _source_has(path: Path, fname: str, needle: str) -> bool:
    return needle in ast.get_source_segment(
        path.read_text(encoding="utf-8"), _func(path, fname)
    ) or any(
        needle in ast.get_source_segment(path.read_text(encoding="utf-8"), n)
        for n in ast.walk(_tree(path))
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)) and n.name == fname
    )


def _has_function(path: Path, name: str) -> bool:
    return any(
        isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)) and n.name == name
        for n in ast.walk(_tree(path))
    )


def _health_fields() -> tuple[str, ...]:
    return tuple(_dict_keys(_return_dict(_func(_WEB_STATUS, "get_health"))))


def _gateway_status_fields() -> tuple[str, ...]:
    return tuple(_dict_keys(_return_dict(_func(_WEB_STATUS, "_resolve_gateway_status"))))


# Import-time drift assertions: the mirrors must equal the real pinned source shapes.
assert _health_fields() == HEALTH_FIELDS
assert _gateway_status_fields() == GATEWAY_STATUS_FIELDS
assert set(_frozenset_literal(_WEB_STATUS, "_PRIVATE_PLATFORM_ENTRY_KEYS")) \
       == set(PRIVATE_PLATFORM_KEYS)
assert _module_re_pattern(_WEB_STATUS, "_PROFILE_PLATFORM_STATUS_KEY_RE") == PROFILE_PLATFORM_KEY_PATTERN
assert set(_frozenset_literal(_GATEWAY_STATUS, "WATCHDOG_EXIT_REASONS")) == set(WATCHDOG_EXIT_REASONS)
assert _assign_literal(_GATEWAY_STATUS, "_EPOCH_MIN_PLAUSIBLE") == EPOCH_MIN_PLAUSIBLE
assert _class_fields(_GATEWAY_STATUS, "StormInfo") == STORM_INFO_FIELDS
assert _kw_defaults(_GATEWAY_STATUS, "record_start_and_check_storm") == {
    "max_starts": STORM_MAX_STARTS,
    "window_s": STORM_WINDOW_S,
    "backoff_cap_s": STORM_BACKOFF_CAP_S,
}
assert _class_fields(_DOCTOR_REPORT, "Finding") == FINDING_FIELDS
assert _source_has(_DOCTOR_REPORT, "check_bool", "return bool(cond)")
assert _assign_literal(_LOGGING, "COMPONENT_PREFIXES") == dict(COMPONENT_PREFIXES)
assert tuple(_assign_literal(_LOGGING, "_NOISY_LOGGERS")) == NOISY_LOGGERS
assert _source_has(_LOGGING, "canonical_logger_name", 'removeprefix("hermes_agent.")')
assert _has_function(_LOGGING, "redact_detached_stdio") and _has_function(_REDACT, "redact_sensitive_text")
assert _assign_literal(_LOGS, "_LEVEL_ORDER") == LEVEL_ORDER
assert _source_has(_LOGS, "_matches_filters", "_LEVEL_ORDER.get(level, 0)")
assert _source_has(_WARN_NOTIFY, "is_diagnostic_notice", "credits.")
assert _source_has(_WARN_NOTIFY, "present_notification", "warning_notifications_enabled")
assert _source_has(_RUN_NOTIFY, "_deliver_platform_notice", "notice_delivery")
assert _source_has(_RUN_NOTIFY, "_deliver_platform_notice", '"public", "private"')
assert _assign_literal(_PROMPT_SURFACE, "CHARS_PER_TOKEN") == CHARS_PER_TOKEN
assert _kw_defaults(_PROMPT_SURFACE, "summarize") == {
    "line_limit": SURFACE_LINE_LIMIT, "char_limit": SURFACE_CHAR_LIMIT,
}
assert _has_function(_PROMPT_SURFACE, "_signed") and _has_function(_PROMPT_SURFACE, "_tok")
assert set(FACT_KEYS) == {
    "base_version", "display_version", "commit", "boot_commit", "code_sha", "code_version",
    "auth_required", "gateway_running", "local_state", "desired_state", "exit_reason",
    "watchdog_exit", "updated_at", "now_epoch", "served_profiles", "runtime_stale",
    "heartbeat_age_s", "remote_health", "config_loaded", "configured_platforms",
    "runtime_platforms", "cond", "fail", "path_exists", "should_fix", "error_text",
    "on_error_mode", "prior_issues", "prior_manual", "prior_fixed", "level", "min_level",
    "logger_name", "component_prefixes", "noisy_logger", "message", "has_secret",
    "secret_key", "user_content", "detached_stdio", "event_type", "diagnostic_marker",
    "notice_level", "notice_key", "internal", "notification_category", "suppress_warnings",
    "notice_delivery", "has_user_id", "private_send_ok", "sample_every_s", "now",
    "sampled_at", "deadline", "metric_value", "canary_threshold", "start_count",
    "storm_window_s", "max_starts", "backoff_cap_s",
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _iso_string(raw: str) -> str | None:
    """Pure RFC3339 coercion of an ISO string (gateway.status.normalize_updated_at)."""
    text = raw.strip()
    if text.endswith(("Z", "z")):
        text = text[:-1] + "+00:00"
    if not re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?(Z|[+-]\d{2}:\d{2})?", text):
        return None
    if not re.search(r"(Z|[+-]\d{2}:\d{2})$", text):
        text += "+00:00"
    return text


def _epoch_string(seconds: float, now: float) -> str | None:
    if isinstance(seconds, bool) or not math.isfinite(seconds):
        return None
    if seconds < EPOCH_MIN_PLAUSIBLE or seconds > now + 86400:
        return None
    return datetime.fromtimestamp(int(seconds), tz=timezone.utc).isoformat()


def _normalize_updated_at(value: Any, now: float) -> str | None:
    if isinstance(value, str):
        return _iso_string(value)
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return _epoch_string(float(value), now)
    return None


def _status_key_allowed(key: Any, configured: set[str] | None) -> bool:
    if not isinstance(key, str):
        return False
    if ":" in key:
        return bool(_PLATFORM_RE.fullmatch(key))
    return configured is None or key in configured


def _public_entry(value: Any) -> Any:
    if not isinstance(value, dict):
        return value
    return {k: v for k, v in value.items() if k not in PRIVATE_PLATFORM_KEYS}


def _health(f: dict) -> dict:
    attachable = bool(f["commit"]) and f["commit"] == f["boot_commit"]
    stamp_complete = bool(f["code_sha"]) and bool(f["code_version"])
    return {
        "kind": "health", "ok": True, "version": f["base_version"],
        "display_version": f["display_version"], "commit": f["commit"],
        "auth_required": bool(f["auth_required"]), "attachable": attachable,
        "stamp_complete": stamp_complete,
    }


def _gateway_state(f: dict) -> dict:
    state: str | None = f["local_state"] or None
    source = "local"
    heartbeat: float | None = None
    if not f["gateway_running"]:
        # gateway.status.retained_gateway_state: a durable stop outranks retained failures.
        if f["desired_state"] != "stopped":
            if f["local_state"] == "startup_failed":
                state = "startup_failed"
            elif f["local_state"] == "degraded" and f["watchdog_exit"]:
                state = "degraded"
            else:
                state = "stopped"
        else:
            state = "stopped"
        source = "retained"
    elif f["remote_health"] and state in (None, "stopped"):
        state = "running"
        source = "remote_override"
    elif state in ("running", "degraded", "starting") and f["runtime_stale"]:
        heartbeat = float(f["heartbeat_age_s"])
        source = "stale_heartbeat"
    if f["gateway_running"] and state is None and f["remote_health"]:
        state = "running"
        source = "default_running"

    configured = set(f["configured_platforms"]) if f["config_loaded"] else None
    platforms = {
        key: _public_entry(value)
        for key, value in f["runtime_platforms"].items()
        if _status_key_allowed(key, configured)
    }
    if f["gateway_running"]:
        pass
    elif state == "startup_failed":
        platforms = {
            key: value for key, value in platforms.items()
            if isinstance(value, dict) and value.get("state") == "fatal"
        }
    else:
        platforms = {}

    exit_reason = None if state == "stopped" else (f["exit_reason"] or None)
    shared = [str(p) for p in f["served_profiles"]] if f["gateway_running"] \
        and isinstance(f["served_profiles"], list) else None
    return {
        "kind": "gateway_state", "gateway_running": bool(f["gateway_running"]),
        "gateway_state": state, "gateway_exit_reason": exit_reason,
        "gateway_updated_at": _normalize_updated_at(f["updated_at"], f["now_epoch"]),
        "gateway_platforms": platforms, "gateway_heartbeat_stale_s": heartbeat,
        "gateway_shared_with": shared, "state_source": source,
    }


def _doctor(f: dict) -> dict:
    check_status = "ok" if f["cond"] else ("fail" if f["fail"] else "warn")
    if f["path_exists"]:
        dir_status = "exists"
    elif f["should_fix"]:
        dir_status = "created"
    else:
        dir_status = "missing"
    issues = int(f["prior_issues"]) + (0 if f["cond"] or not f["fail"] else 1)
    manual = int(f["prior_manual"]) + (0 if f["cond"] else 1) \
        + (1 if dir_status == "missing" else 0)
    fixed = int(f["prior_fixed"]) + (1 if dir_status == "created" else 0)
    has_error = bool(f["error_text"])
    swallowed = has_error and f["on_error_mode"] in ("warn", "silent")
    emitted = swallowed and f["on_error_mode"] == "warn"
    return {
        "kind": "doctor", "check_status": check_status, "dir_status": dir_status,
        "issues_count": issues, "manual_count": manual, "fixed_count": fixed,
        "swallowed": swallowed, "emitted": emitted,
    }


def _canonical_logger_name(name: str) -> str:
    return name.removeprefix("hermes_agent.")


def _component_of(name: str) -> str:
    canonical = _canonical_logger_name(name)
    for component, prefixes in COMPONENT_PREFIXES.items():
        if canonical.startswith(tuple(prefixes)):
            return component
    return ""


def _log_record(f: dict) -> dict:
    level_idx = LEVEL_ORDER.get(f["level"], 0)
    min_idx = LEVEL_ORDER.get(f["min_level"], 0)
    level_ok = f["level"] not in LEVEL_ORDER or level_idx >= min_idx
    canonical = _canonical_logger_name(f["logger_name"])
    component = _component_of(f["logger_name"])
    prefixes = tuple(f["component_prefixes"])
    component_ok = not prefixes or canonical.startswith(prefixes)
    admitted = level_ok and component_ok and not f["noisy_logger"]
    secret_named = str(f["secret_key"]).strip().lower() in SECRET_FIELD_NAMES
    redacted = bool(f["has_secret"]) or bool(f["detached_stdio"]) or secret_named
    public_safe = not (level_idx >= LEVEL_ORDER["INFO"] and bool(f["user_content"]))
    if redacted:
        safe = "[REDACTED]"
    elif not public_safe:
        safe = "[OMITTED]"
    else:
        safe = f["message"]
    return {
        "kind": "log_record", "level_ok": level_ok, "admitted": admitted,
        "redacted": redacted, "safe_message": safe, "component": component,
        "public_safe": public_safe,
    }


def _alert(f: dict) -> dict:
    is_warning = f["event_type"] == "warn" or bool(f["diagnostic_marker"])
    is_diagnostic = f["notice_level"] in DIAGNOSTIC_LEVELS \
        or str(f["notice_key"]).startswith(CREDITS_PREFIX)
    enabled = not bool(f["suppress_warnings"])
    metadata = bool(f["internal"]) and f["notification_category"] == "diagnostic"
    muted = metadata and not enabled
    presented = not (is_diagnostic and not enabled)
    if muted:
        route = "suppressed"
    elif f["notice_delivery"] == "private" and f["has_user_id"] and f["private_send_ok"]:
        route = "private"
    elif f["notice_delivery"] == "private" and f["has_user_id"]:
        route = "public"  # send_private_notice failed -> public fallback
    else:
        route = "public"
    return {
        "kind": "alert", "is_warning_status": is_warning,
        "is_diagnostic_notice": is_diagnostic, "warnings_enabled": enabled,
        "route": route, "muted": muted, "presented": presented,
        "diagnostic_metadata": metadata,
    }


def _metric(f: dict) -> dict:
    due = (f["now"] - f["sampled_at"] >= f["sample_every_s"]) or f["now"] >= f["deadline"]
    exceeded = f["metric_value"] > f["canary_threshold"]
    storm = int(f["start_count"]) > int(f["max_starts"])
    backoff = min(float(f["backoff_cap_s"]),
                  5.0 * (2 ** min(int(f["start_count"]) - int(f["max_starts"]), 6))) if storm else 0.0
    band = "storm" if storm else ("canary" if exceeded else "nominal")
    return {
        "kind": "metric", "sample_due": due, "canary_exceeded": exceeded, "storm": storm,
        "backoff_s": backoff, "seen_count": int(f["start_count"]),
        "window_s": float(f["storm_window_s"]), "band": band,
    }


_RECOMPUTE = {
    "health": _health, "gateway_state": _gateway_state, "doctor": _doctor,
    "log_record": _log_record, "alert": _alert, "metric": _metric,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _platform(state: str, *, writer_pid: int | None = None) -> dict:
    entry = {"state": state, "detail": "account"}
    if writer_pid is not None:
        entry["writer_pid"] = writer_pid
        entry["writer_start_time"] = 1700000000.0
    return entry


def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        # health / version stamp
        "base_version": "0.9.9", "display_version": "v0.9.9", "commit": "abc1234",
        "boot_commit": "abc1234", "code_sha": "deadbeef", "code_version": "0.9.9+meta",
        "auth_required": False,
        # gateway_state
        "gateway_running": True, "local_state": "running", "desired_state": "running",
        "exit_reason": "", "watchdog_exit": False, "updated_at": None,
        "now_epoch": 1700000000.0, "served_profiles": [], "runtime_stale": False,
        "heartbeat_age_s": 0.0, "remote_health": False, "config_loaded": True,
        "configured_platforms": ["telegram", "discord"], "runtime_platforms": {},
        # doctor
        "cond": True, "fail": False, "path_exists": True, "should_fix": False,
        "error_text": "", "on_error_mode": "propagate", "prior_issues": 0,
        "prior_manual": 0, "prior_fixed": 0,
        # log_record
        "level": "INFO", "min_level": "INFO", "logger_name": "agent.turn",
        "component_prefixes": [], "noisy_logger": False, "message": "turn ok",
        "has_secret": False, "secret_key": "", "user_content": False,
        "detached_stdio": False,
        # alert
        "event_type": "info", "diagnostic_marker": False, "notice_level": "info",
        "notice_key": "", "internal": False, "notification_category": "",
        "suppress_warnings": False, "notice_delivery": "public", "has_user_id": False,
        "private_send_ok": False,
        # metric
        "sample_every_s": 1.0, "now": 100.0, "sampled_at": 99.0, "deadline": 200.0,
        "metric_value": 1.0, "canary_threshold": 5.0, "start_count": 2,
        "storm_window_s": 120.0, "max_starts": 5, "backoff_cap_s": 300.0,
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert set(expected) <= set(VERDICT_KEYS[kind]), (name, set(expected) ^ set(VERDICT_KEYS[kind]))
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── health / version stamp (5) ─────────────────────────────────────────────
    add("health", "health_boot_commit_matches_is_attachable", _facts())
    add("health", "health_stale_serve_refuses_attach", _facts(commit="old1234"))
    add("health", "health_unknown_boot_commit_refuses_attach", _facts(boot_commit=""))
    add("health", "health_missing_code_stamp_fails_completeness",
        _facts(code_sha="", code_version=""))
    add("health", "health_auth_gate_advertised", _facts(auth_required=True))

    # ── gateway_state derivation (10) ─────────────────────────────────────────
    add("gateway_state", "state_running_local", _facts())
    add("gateway_state", "state_stopped_clears_exit_reason",
        _facts(gateway_running=False, local_state="running", exit_reason="clean"))
    add("gateway_state", "state_retained_startup_failure",
        _facts(gateway_running=False, local_state="startup_failed", exit_reason="auth failed"))
    add("gateway_state", "state_durable_stop_outranks_failure",
        _facts(gateway_running=False, local_state="startup_failed", desired_state="stopped",
               exit_reason="auth failed"))
    add("gateway_state", "state_watchdog_degraded_kept",
        _facts(gateway_running=False, local_state="degraded", watchdog_exit=True,
               exit_reason="loop_liveness_watchdog"))
    add("gateway_state", "state_remote_override_from_stale_file",
        _facts(remote_health=True, local_state="stopped"))
    add("gateway_state", "state_stale_heartbeat_reported",
        _facts(local_state="running", runtime_stale=True, heartbeat_age_s=305.0))
    add("gateway_state", "state_platforms_strip_writer_identity",
        _facts(runtime_platforms={"telegram": _platform("connected", writer_pid=42),
                                  "discord": _platform("fatal")}))
    add("gateway_state", "state_startup_failure_keeps_only_fatal_platforms",
        _facts(gateway_running=False, local_state="startup_failed",
               runtime_platforms={"telegram": _platform("connected"),
                                  "discord": _platform("fatal")}))
    add("gateway_state", "state_public_key_grammar_and_updated_at",
        _facts(runtime_platforms={"default:telegram": _platform("connected"),
                                  "Bad:KEY": _platform("fatal"), "unknown": _platform("fatal")},
               updated_at="2026-11-29T10:00:00Z", served_profiles=["default", "alpha"]))
    add("gateway_state", "state_epoch_updated_at_normalized",
        _facts(updated_at=1700000000))
    add("gateway_state", "state_garbage_updated_at_is_null",
        _facts(updated_at="not-a-date", local_state="running"))
    add("gateway_state", "state_config_load_failure_passes_plain_keys",
        _facts(config_loaded=False,
               runtime_platforms={"telegram": _platform("connected"), "unknown": _platform("fatal")}))

    # ── doctor verdicts (6) ────────────────────────────────────────────────────
    add("doctor", "doctor_ok_check", _facts())
    add("doctor", "doctor_warn_check_is_manual_issue", _facts(cond=False))
    add("doctor", "doctor_fail_check_is_issue", _facts(cond=False, fail=True))
    add("doctor", "doctor_ensure_dir_creates_and_counts_fixed",
        _facts(path_exists=False, should_fix=True))
    add("doctor", "doctor_ensure_dir_missing_is_manual", _facts(path_exists=False))
    add("doctor", "doctor_error_warn_swallowed_and_emitted",
        _facts(error_text="boom", on_error_mode="warn", cond=False))

    # ── log_record redaction / level gating (8) ───────────────────────────────
    add("log_record", "log_info_turn_line_admitted", _facts())
    add("log_record", "log_debug_below_minimum_dropped", _facts(level="DEBUG"))
    add("log_record", "log_component_filter_restricts", _facts(
        component_prefixes=["gateway"], logger_name="agent.turn"))
    add("log_record", "log_component_prefix_match", _facts(
        component_prefixes=["gateway"], logger_name="gateway.run"))
    add("log_record", "log_noisy_logger_dropped", _facts(noisy_logger=True))
    add("log_record", "log_secret_value_never_emitted", _facts(
        message="token DO-NOT-EMIT-MARKER here", has_secret=True, secret_key="token"))
    add("log_record", "log_secret_named_field_never_emitted", _facts(
        message="value", secret_key="api_key"))
    add("log_record", "log_user_content_hidden_at_info", _facts(user_content=True))

    # ── alert routing (6) ──────────────────────────────────────────────────────
    add("alert", "alert_human_notice_goes_public", _facts())
    add("alert", "alert_warning_status_marker", _facts(event_type="warn"))
    add("alert", "alert_diagnostic_notice_from_level", _facts(notice_level="error"))
    add("alert", "alert_credits_diagnostic_is_automatic", _facts(notice_key="credits.restored"))
    add("alert", "alert_private_delivery_when_user_id", _facts(
        notice_delivery="private", has_user_id=True, private_send_ok=True))
    add("alert", "alert_private_failure_falls_back_public", _facts(
        notice_delivery="private", has_user_id=True, private_send_ok=False))
    add("alert", "alert_suppressed_diagnostic_is_muted", _facts(
        internal=True, notification_category="diagnostic", notice_level="warn",
        suppress_warnings=True))

    # ── metric sampling / canary thresholds (5) ───────────────────────────────
    add("metric", "metric_sample_due_after_interval", _facts(sampled_at=90.0))
    add("metric", "metric_sample_throttled_before_interval", _facts(sampled_at=99.5))
    add("metric", "metric_deadline_due_overrides_throttle", _facts(
        sampled_at=99.5, deadline=99.0))
    add("metric", "metric_canary_threshold_exceeded", _facts(metric_value=9.0))
    add("metric", "metric_storm_backoff_capped", _facts(start_count=20, canary_threshold=1.0))

    # Every verdict kind must cover its whole allowlist across the recorded cases.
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
            "All facts injected (no clock/env/DB/fs/thread). Shapes read with ast from "
            "hermes_cli/web_routers/status.py, gateway/status.py, hermes_cli/doctor_report.py, "
            "hermes_logging.py, agent/redact.py, hermes_cli/logs.py, "
            "gateway/warning_notifications.py, gateway/run_notifications.py and "
            "scripts/ci/prompt_surface.py. Redaction verdicts never carry a raw secret value."
        ),
        "kinds": list(KINDS),
        "health_fields": list(HEALTH_FIELDS),
        "gateway_status_fields": list(GATEWAY_STATUS_FIELDS),
        "private_platform_keys": list(PRIVATE_PLATFORM_KEYS),
        "profile_platform_key_pattern": PROFILE_PLATFORM_KEY_PATTERN,
        "watchdog_exit_reasons": list(WATCHDOG_EXIT_REASONS),
        "epoch_min_plausible": EPOCH_MIN_PLAUSIBLE,
        "storm_info_fields": list(STORM_INFO_FIELDS),
        "storm_max_starts": STORM_MAX_STARTS,
        "storm_window_s": STORM_WINDOW_S,
        "storm_backoff_cap_s": STORM_BACKOFF_CAP_S,
        "finding_fields": list(FINDING_FIELDS),
        "level_order": LEVEL_ORDER,
        "component_prefixes": {k: list(v) for k, v in COMPONENT_PREFIXES.items()},
        "noisy_loggers": list(NOISY_LOGGERS),
        "secret_field_names": list(SECRET_FIELD_NAMES),
        "diagnostic_levels": list(DIAGNOSTIC_LEVELS),
        "credits_prefix": CREDITS_PREFIX,
        "notice_delivery_choices": list(NOTICE_DELIVERY_CHOICES),
        "chars_per_token": CHARS_PER_TOKEN,
        "surface_line_limit": SURFACE_LINE_LIMIT,
        "surface_char_limit": SURFACE_CHAR_LIMIT,
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    doc = _build()
    # Hard safety gate: a redaction verdict must never contain the raw secret marker.
    marker = "DO-NOT-EMIT-MARKER"
    for case in doc["cases"]:
        if marker in json.dumps(case["expected"], ensure_ascii=False):
            raise AssertionError(f"secret leaked into expected verdict for {case['name']}")
    OUT.write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
