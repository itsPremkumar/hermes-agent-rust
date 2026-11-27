"""Record deterministic Desktop boot-wave RPC cases for the Rust pure decision cores.

The fixture is read-only against the real Python wire declarations and constants:

* ``tui_gateway/contracts/*.py`` — Pydantic result/param classes, read with :mod:`ast`
  (no import, no pydantic, no gateway process) so their field lists become the
  ``wire_shapes`` drift guard;
* ``hermes_cli/anon_auth.py`` / ``utils/env.py`` — the free-tier wire constants and the shared
  truthy-string set, also read with :mod:`ast`.

Every case injects its facts: no config file, clock, environment, profile home, credential store,
plugin manager, provider probe, listener, ticket or agent is touched. The expected values are the
handlers' result dicts as pinned by the citations in ``rust/hermes_backend/src/gateway_desktop.rs``.
The Rust replay is ``rust/hermes_backend/tests/gateway_desktop_parity.rs``; the freshness guard is
``migration/test_gateway_desktop_parity.py``.

Run with the pinned test python (stdlib-only; no repo imports are required):
    <test python> migration/gen_gateway_desktop_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
CONTRACTS = _REPO / "tui_gateway" / "contracts"
ANON_AUTH = _REPO / "hermes_cli" / "anon_auth.py"
ENV_UTILS = _REPO / "utils" / "env.py"
OUT = _REPO / "migration" / "fixtures" / "gateway_desktop.json"

METHODS = [
    "setup.runtime_check",
    "free_tier.status",
    "config.show",
    "model.options",
    "profiles.list",
    "plugins.list",
]
UNKNOWN_METHODS = ["bogus.method", "plugins.lists"]
# The canonical plugins.list owner refuses ANY params (gateway/session_discovery.py:44-45).
DECLINES = [
    {"name": "plugins_params_refused", "method": "plugins.list", "params": {"profile": "default"}},
    {"name": "plugins_positional_refused", "method": "plugins.list", "params": ["legacy"]},
]

# (module, class) -> the real Pydantic wire class. The field list is recorded, never invented.
WIRE_CLASSES = {
    "SetupRuntimeCheckResult": ("config_free_tier_control.py", "SetupRuntimeCheckResult"),
    "FreeTierStatusResult": ("config_free_tier_control.py", "FreeTierStatusResult"),
    "FreeTierChallengePayload": ("config_free_tier_control.py", "FreeTierChallengePayload"),
    "ConfigShowResult": ("tools_commands.py", "ConfigShowResult"),
    "ConfigSection": ("tools_commands.py", "ConfigSection"),
    "ModelOptionProvider": ("config_free_tier_control.py", "ModelOptionProvider"),
    "ModelOptionsResult": ("config_free_tier_control.py", "ModelOptionsResult"),
    "ProfilesListResult": ("profiles_vault_complete_foreign_subagents.py", "ProfilesListResult"),
    "ProfileRow": ("profiles_vault_complete_foreign_subagents.py", "ProfileRow"),
    "PluginsListResult": ("tools_mcp_plugins.py", "PluginsListResult"),
    "LegacyPluginRow": ("tools_mcp_plugins.py", "LegacyPluginRow"),
    "PluginToolsetRow": ("tools_mcp_plugins.py", "PluginToolsetRow"),
}
# Field lists the Rust builders must keep in step with (from the classes above).
WIRE_FIELDS = {
    "SetupRuntimeCheckResult": ["ok", "provider", "model", "source", "error", "error_code",
                                "free_tier_route", "profile"],
    "FreeTierStatusResult": ["has_guest", "enabled", "available", "notice_pending", "model",
                             "label", "error", "error_code", "retryable", "retry_after",
                             "challenge", "nudge_due_in", "connector_nudge_due_in"],
    "FreeTierChallengePayload": ["type", "url", "required", "expires_in", "message", "attempt"],
    "ConfigShowResult": ["sections"],
    "ConfigSection": ["title", "rows"],
    "ModelOptionProvider": ["slug", "name", "models", "total_models", "is_current",
                            "is_user_defined", "source", "aliases", "api_url", "auth_type",
                            "authenticated", "key_env", "warning", "featured_models",
                            "capabilities", "pricing", "pricing_pending", "free_tier",
                            "free_tier_pending", "free_tier_row", "unavailable_models",
                            "plan_usage", "usage_levels", "limit", "usage"],
    "ModelOptionsResult": ["providers", "model", "provider"],
    "ProfilesListResult": ["profiles", "bot_mode_protocol", "install_id"],
    "ProfileRow": ["name", "path", "is_default", "model", "provider", "description",
                   "display_name", "skill_count", "previous_names", "last_session",
                   "worker_session", "canonical_session", "ui_meta_revisions", "ui_meta",
                   "has_avatar"],
    "PluginsListResult": ["plugins", "toolsets", "portable_mcp_servers"],
    "LegacyPluginRow": ["name", "version", "enabled", "key", "tools", "hooks", "commands", "error"],
    "PluginToolsetRow": ["key", "label", "description"],
}

# Freshness fact-shape allowlists. Every recorded case carries exactly these keys for its method;
# sorted() normalises any set-derived iteration order before comparison.
FACT_KEYS: dict[str, tuple[str, ...]] = {
    "setup.runtime_check": (
        "cfg_model_provider", "credentials_present", "exception_error", "exception_error_code",
        "missing_credentials_suffix", "model", "profile", "profile_exists", "provider",
        "provider_configured", "source", "startup_provider", "welcome_host",
    ),
    "free_tier.status": (
        "available", "challenge", "connector_nudge_due_in", "has_guest", "label",
        "mint_error", "mint_error_code", "mint_retry_after", "mint_retryable", "model",
        "notice_pending", "nudge_due_in", "trial_claimable",
    ),
    "config.show": ("api_key", "base_url", "config_path", "cwd", "max_turns_label", "model",
                    "toolsets", "verbose"),
    "model.options": ("canonical_providers", "current_model", "current_provider",
                      "excluded_providers", "providers", "routing_aggregators"),
    "profiles.list": ("bot_mode_protocol", "install_id", "profiles"),
    "plugins.list": ("plugins", "portable_mcp_servers", "toolsets"),
}
# Superset of verdict keys. Sparse verdicts (readiness/free-tier refusals) are a subset; the union
# across cases must cover the allowlist.
EXPECTED_KEYS: dict[str, tuple[str, ...]] = {
    "setup.runtime_check": tuple(WIRE_FIELDS["SetupRuntimeCheckResult"]),
    "free_tier.status": tuple(WIRE_FIELDS["FreeTierStatusResult"]),
    "config.show": ("sections",),
    "model.options": tuple(WIRE_FIELDS["ModelOptionsResult"]),
    "profiles.list": tuple(WIRE_FIELDS["ProfilesListResult"]),
    "plugins.list": tuple(WIRE_FIELDS["PluginsListResult"]),
}
PROVIDER_FACT_KEYS = ("explicit", "is_current", "is_user_defined", "models", "name", "row",
                      "slug", "source")
CANONICAL_FACT_KEYS = ("name", "slug")
PROFILE_FACT_KEYS = tuple(WIRE_FIELDS["ProfileRow"])
PLUGIN_FACT_KEYS = tuple(WIRE_FIELDS["LegacyPluginRow"])
TOOLSET_FACT_KEYS = tuple(WIRE_FIELDS["PluginToolsetRow"])

_SOURCES = {
    "setup.runtime_check": "tui_gateway/contracts/config_free_tier_control.py:131-151; "
                           "tui_gateway/methods_config.py:354-380,425-481",
    "free_tier.status": "tui_gateway/contracts/config_free_tier_control.py:193-217; "
                        "tui_gateway/methods_free_tier.py:20-58; hermes_cli/anon_auth.py:49,61",
    "config.show": "tui_gateway/contracts/tools_commands.py:346-362; "
                   "tui_gateway/methods_tools.py:1222-1238",
    "model.options": "tui_gateway/contracts/config_free_tier_control.py:451-579; "
                     "tui_gateway/methods_complete.py:320-332; "
                     "hermes_cli/inventory.py:76-154,686-857",
    "profiles.list": "tui_gateway/contracts/profiles_vault_complete_foreign_subagents.py:153-187; "
                     "tui_gateway/methods_profiles.py:223-293; utils/env.py:8-17",
    "plugins.list": "tui_gateway/contracts/tools_mcp_plugins.py:584-614; "
                    "gateway/session_discovery.py:38-62",
}


# --------------------------------------------------------------------------- #
# Read real shapes and constants (stdlib only)
# --------------------------------------------------------------------------- #

def _class_fields(module: str, class_name: str) -> list[str]:
    tree = ast.parse((CONTRACTS / module).read_text(encoding="utf-8"), filename=module)
    for node in tree.body:
        if not isinstance(node, ast.ClassDef) or node.name != class_name:
            continue
        fields: list[str] = []
        for stmt in node.body:
            if not isinstance(stmt, ast.AnnAssign) or not isinstance(stmt.target, ast.Name):
                continue
            fields.append(stmt.target.id)
        return fields
    raise AssertionError(f"{module}: class {class_name} not found")


def _module_constants(path: Path, names: tuple[str, ...]) -> dict[str, Any]:
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    found: dict[str, Any] = {}
    for node in tree.body:
        if not isinstance(node, ast.Assign) or len(node.targets) != 1:
            continue
        target = node.targets[0]
        if isinstance(target, ast.Name) and target.id in names:
            value = node.value
            if isinstance(value, ast.Call) and isinstance(value.func, ast.Name):
                # e.g. ``TRUTHY_STRINGS = frozenset({...})`` — read the literal argument.
                assert value.func.id == "frozenset" and len(value.args) == 1
                value = value.args[0]
            found[target.id] = ast.literal_eval(value)
    missing = set(names) - set(found)
    assert not missing, f"{path}: constants {sorted(missing)} not found"
    return found


CONSTANTS = _module_constants(ANON_AUTH, ("GUEST_MODEL", "FREE_TIER_LABEL"))
TRUTHY_STRINGS = frozenset(_module_constants(ENV_UTILS, ("TRUTHY_STRINGS",))["TRUTHY_STRINGS"])
GUEST_MODEL = CONSTANTS["GUEST_MODEL"]
FREE_TIER_LABEL = CONSTANTS["FREE_TIER_LABEL"]
assert GUEST_MODEL == "nous/welcome", "hermes_cli.anon_auth.GUEST_MODEL drifted; update the Rust mirror"
assert FREE_TIER_LABEL == "Nous · free tier", (
    "hermes_cli.anon_auth.FREE_TIER_LABEL drifted; update the Rust mirror"
)
assert TRUTHY_STRINGS == frozenset({"1", "true", "yes", "on"}), "utils.env.TRUTHY_STRINGS drifted"


def _verify_wire_shapes() -> dict[str, list[str]]:
    shapes: dict[str, list[str]] = {}
    for name, (module, cls) in WIRE_CLASSES.items():
        actual = _class_fields(module, cls)
        assert actual == WIRE_FIELDS[name], f"{cls}: {actual} != {WIRE_FIELDS[name]}"
        shapes[name] = actual
    return shapes


# --------------------------------------------------------------------------- #
# Pure decision mirrors (no imports of the real handlers, no service calls)
# --------------------------------------------------------------------------- #

def _truthy(value: Any, default: bool) -> bool:
    if value is None:
        return default
    if isinstance(value, str):
        return value.strip().lower() in TRUTHY_STRINGS
    return bool(value)


def _runtime_check(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    if facts["exception_error"]:
        verdict: dict[str, Any] = {"ok": False, "error": facts["exception_error"]}
        if facts["exception_error_code"]:
            verdict["error_code"] = facts["exception_error_code"]
        return verdict
    requested_provider = str(params.get("provider") or "").strip()
    requested = str(params.get("profile") or facts["profile"] or "").strip()
    if requested and not facts["profile_exists"]:
        return {"ok": False, "error": f"Profile '{requested}' does not exist on this backend.",
                "profile": requested}
    blamed = (requested_provider or facts["startup_provider"] or facts["cfg_model_provider"]
              or facts["provider"])
    scoped = {"profile": requested} if requested else {}

    def fail(error: str, source: str) -> dict[str, Any]:
        return {"ok": False, "provider": blamed, "model": facts["model"], "source": source,
                "error": error, **scoped}

    if (not facts["provider_configured"] and facts["provider"] == "bedrock"
            and facts["source"] in ("iam-role", "aws-sdk-default-chain")):
        return fail("No Hermes provider is configured.", facts["source"])
    if not facts["credentials_present"]:
        suffix = facts["missing_credentials_suffix"] or "api_key"
        return fail(f"No usable credentials found for {blamed}.{suffix}", facts["source"])
    return {"ok": True, "provider": facts["provider"], "model": facts["model"],
            "source": facts["source"],
            "free_tier_route": facts["provider"] == "nous" and facts["welcome_host"], **scoped}


def _free_tier(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    enabled = facts["available"] or facts["trial_claimable"]
    verdict: dict[str, Any] = {
        "has_guest": facts["has_guest"], "enabled": enabled, "available": facts["available"],
        "notice_pending": bool(facts["available"] and facts["notice_pending"]),
        "model": facts["model"], "label": facts["label"],
    }
    if facts["nudge_due_in"] is not None:
        verdict["nudge_due_in"] = facts["nudge_due_in"]
    if facts["connector_nudge_due_in"] is not None:
        verdict["connector_nudge_due_in"] = facts["connector_nudge_due_in"]
    if enabled and not facts["has_guest"]:
        for key in ("error", "error_code", "retryable", "retry_after"):
            value = facts[f"mint_{key}"]
            if value is not None:
                verdict[key] = value
    if facts["challenge"] is not None:
        verdict["challenge"] = facts["challenge"]
    return verdict


def _config_show(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    api_key = facts["api_key"]
    masked = f"****{api_key[-4:]}" if len(api_key) > 4 else "(not set)"
    base_url = facts["base_url"] or "(default)"
    toolsets = ", ".join(facts["toolsets"]) if facts["toolsets"] else "all"
    verbose = "True" if facts["verbose"] else "False"
    return {"sections": [
        {"title": "Model", "rows": [["Model", facts["model"]], ["Base URL", base_url],
                                    ["API Key", masked]]},
        {"title": "Agent", "rows": [["Max Turns", facts["max_turns_label"]],
                                    ["Toolsets", toolsets], ["Verbose", verbose]]},
        {"title": "Environment", "rows": [["Working Dir", facts["cwd"]],
                                          ["Config File", facts["config_path"]]]},
    ]}


def _model_options(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    explicit_only = _truthy(params.get("explicit_only"), False)
    include_unconfigured = _truthy(params.get("include_unconfigured"), False)
    current = facts["current_provider"].strip().lower()

    def is_explicit(row: dict[str, Any]) -> bool:
        slug = row["slug"].strip().lower()
        if not slug:
            return False
        return bool(row["is_user_defined"] or (current and slug == current)
                    or row["source"] == "local-runtime" or row["explicit"])

    rows = [dict(row["row"]) for row in facts["providers"]
            if not explicit_only or is_explicit(row)]
    aggregators = {slug.lower() for slug in facts["routing_aggregators"]}
    user_models: set[str] = set()
    for row in facts["providers"]:
        if ((not explicit_only or is_explicit(row)) and row["is_user_defined"]
                and row["slug"].lower() not in aggregators):
            user_models.update(model.lower() for model in row["models"])
    if user_models:
        for row in rows:
            if str(row.get("slug") or "").lower() not in aggregators:
                continue
            original = row.get("models") or []
            filtered = [model for model in original if model.lower() not in user_models]
            if len(filtered) < len(original):
                row["models"] = filtered
                row["total_models"] = len(filtered)
    if include_unconfigured:
        seen = {str(row.get("slug") or "").lower() for row in rows}
        excluded = {slug.strip().lower() for slug in facts["excluded_providers"]}
        for canonical in facts["canonical_providers"]:
            slug = canonical["slug"].lower()
            if slug in seen or slug in excluded:
                continue
            seen.add(slug)
            rows.append({"slug": canonical["slug"], "name": canonical["name"], "models": [],
                         "total_models": 0, "source": "canonical", "authenticated": False})
    order = {entry["slug"].lower(): index
             for index, entry in enumerate(facts["canonical_providers"])}
    rows.sort(key=lambda row: order.get(str(row.get("slug") or "").lower(), len(order)))
    return {"providers": rows, "model": facts["current_model"], "provider": facts["current_provider"]}


def _profiles_list(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    include_sessions = _truthy(params.get("include_sessions"), True)
    rows: list[dict[str, Any]] = []
    for profile in facts["profiles"]:
        row = {
            "name": profile["name"], "path": profile["path"], "is_default": profile["is_default"],
            "model": profile["model"], "provider": profile["provider"],
            "description": profile["description"], "display_name": profile["display_name"],
            "skill_count": profile["skill_count"], "previous_names": profile["previous_names"],
        }
        if include_sessions:
            row["last_session"] = profile["last_session"]
            row["worker_session"] = profile["worker_session"]
            row["canonical_session"] = profile["canonical_session"]
        row["ui_meta_revisions"] = profile["ui_meta_revisions"]
        if isinstance(profile["ui_meta"], dict) and profile["ui_meta"]:
            row["ui_meta"] = profile["ui_meta"]
        row["has_avatar"] = profile["has_avatar"]
        rows.append(row)
    return {"profiles": rows, "bot_mode_protocol": facts["bot_mode_protocol"],
            "install_id": facts["install_id"]}


def _plugins_list(facts: dict[str, Any], params: dict[str, Any]) -> dict[str, Any]:
    return {
        "plugins": [{"name": str(row["name"]), "key": str(row["key"]),
                     "version": str(row["version"]), "enabled": bool(row["enabled"]),
                     "tools": int(row["tools"]), "hooks": int(row["hooks"]),
                     "commands": int(row["commands"]), "error": str(row["error"] or "")}
                    for row in facts["plugins"]],
        "toolsets": [{"key": row["key"], "label": row["label"], "description": row["description"]}
                     for row in facts["toolsets"]],
        "portable_mcp_servers": sorted(set(facts["portable_mcp_servers"])),
    }


HANDLERS = {
    "setup.runtime_check": _runtime_check,
    "free_tier.status": _free_tier,
    "config.show": _config_show,
    "model.options": _model_options,
    "profiles.list": _profiles_list,
    "plugins.list": _plugins_list,
}


# --------------------------------------------------------------------------- #
# Cases
# --------------------------------------------------------------------------- #

def _runtime(**overrides: Any) -> dict[str, Any]:
    facts = {"cfg_model_provider": "", "credentials_present": True, "exception_error": "",
             "exception_error_code": "", "missing_credentials_suffix": "", "model": "",
             "profile": "", "profile_exists": False, "provider": "", "provider_configured": True,
             "source": "", "startup_provider": "", "welcome_host": False}
    facts.update(overrides)
    return facts


def _free(**overrides: Any) -> dict[str, Any]:
    facts = {"available": False, "challenge": None, "connector_nudge_due_in": None,
             "has_guest": False, "label": FREE_TIER_LABEL, "mint_error": None,
             "mint_error_code": None, "mint_retry_after": None, "mint_retryable": None,
             "model": GUEST_MODEL, "notice_pending": False, "nudge_due_in": None,
             "trial_claimable": False}
    facts.update(overrides)
    return facts


def _show(**overrides: Any) -> dict[str, Any]:
    facts = {"api_key": "", "base_url": "", "config_path": "C:/Users/prem/.hermes/config.yaml",
             "cwd": "C:/work", "max_turns_label": "80 turns", "model": "openai/gpt-5",
             "toolsets": [], "verbose": False}
    facts.update(overrides)
    return facts


def _provider(slug: str, name: str, models: list[str], *, is_user_defined: bool = False,
              is_current: bool = False, source: str | None = None, explicit: bool = False,
              authenticated: bool = True, api_url: str | None = None) -> dict[str, Any]:
    row: dict[str, Any] = {"slug": slug, "name": name, "models": list(models),
                           "total_models": len(models), "is_current": is_current,
                           "is_user_defined": is_user_defined, "authenticated": authenticated}
    if source is not None:
        row["source"] = source
    if api_url is not None:
        row["api_url"] = api_url
    return {"slug": slug, "name": name, "models": list(models), "is_user_defined": is_user_defined,
            "is_current": is_current, "source": source, "explicit": explicit, "row": row}


def _canonical(slug: str, name: str) -> dict[str, Any]:
    return {"slug": slug, "name": name}


def _model(**overrides: Any) -> dict[str, Any]:
    facts = {"canonical_providers": [], "current_model": "", "current_provider": "",
             "excluded_providers": [], "providers": [], "routing_aggregators": []}
    facts.update(overrides)
    return facts


def _profile(name: str, *, is_default: bool = False, model: str | None = None,
             provider: str | None = None, with_sessions: bool = True) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "name": name, "path": f"C:/Users/prem/.hermes/profiles/{name}", "is_default": is_default,
        "model": model, "provider": provider, "description": "", "display_name": "",
        "skill_count": 3, "previous_names": [], "last_session": None, "worker_session": None,
        "canonical_session": None, "ui_meta_revisions": {}, "ui_meta": None, "has_avatar": False,
    }
    if with_sessions:
        facts["last_session"] = {"id": f"s-{name}", "title": "hello"}
        facts["canonical_session"] = {"id": f"bot-{name}", "resolved_id": f"bot-{name}"}
    return facts


def _profiles(**overrides: Any) -> dict[str, Any]:
    facts = {"bot_mode_protocol": True, "install_id": "inst-win-42", "profiles": []}
    facts.update(overrides)
    return facts


def _plugin(name: str, **overrides: Any) -> dict[str, Any]:
    facts = {"name": name, "key": name.lower(), "version": "1.2.0", "enabled": True, "tools": 4,
             "hooks": 1, "commands": 2, "error": ""}
    facts.update(overrides)
    return facts


def _toolset(key: str, label: str, description: str) -> dict[str, Any]:
    return {"key": key, "label": label, "description": description}


def _plugins(**overrides: Any) -> dict[str, Any]:
    facts = {"plugins": [], "portable_mcp_servers": [], "toolsets": []}
    facts.update(overrides)
    return facts


def _cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    def case(name: str, method: str, params: dict[str, Any], facts: dict[str, Any]) -> None:
        expected = HANDLERS[method](facts, params)
        record = {"name": name, "method": method, "params": params,
                  "facts": facts, "expected": expected}
        _shape(name, method, record)
        cases.append(record)

    def _shape(name: str, method: str, record: dict[str, Any]) -> None:
        actual = sorted(record["facts"])
        assert actual == sorted(FACT_KEYS[method]), f"{name}: facts {actual}"
        assert set(record["expected"]) <= set(EXPECTED_KEYS[method]), (
            f"{name}: verdict keys {sorted(record['expected'])} outside allowlist")
        if method == "model.options":
            for row in record["facts"]["providers"]:
                assert sorted(row) == sorted(PROVIDER_FACT_KEYS), f"{name}: provider fact shape"
                assert set(row["row"]) <= set(WIRE_FIELDS["ModelOptionProvider"]), (
                    f"{name}: provider wire row outside ModelOptionProvider")
            for row in record["facts"]["canonical_providers"]:
                assert sorted(row) == sorted(CANONICAL_FACT_KEYS), f"{name}: canonical fact shape"
        if method == "profiles.list":
            for row in record["facts"]["profiles"]:
                assert sorted(row) == sorted(PROFILE_FACT_KEYS), f"{name}: profile fact shape"
        if method == "plugins.list":
            for row in record["facts"]["plugins"]:
                assert sorted(row) == sorted(PLUGIN_FACT_KEYS), f"{name}: plugin fact shape"
            for row in record["facts"]["toolsets"]:
                assert sorted(row) == sorted(TOOLSET_FACT_KEYS), f"{name}: toolset fact shape"

    # setup.runtime_check — refusal precedence, pin attribution and the welcome-host route.
    case("runtime_ok_nous_welcome", "setup.runtime_check", {}, _runtime(
        model="nous/welcome", provider="nous", source="api_key", welcome_host=True))
    case("runtime_ok_paid_nous", "setup.runtime_check", {}, _runtime(
        model="gpt-5", provider="nous", source="api_key", welcome_host=False))
    case("runtime_ok_named_profile", "setup.runtime_check", {"profile": "work"}, _runtime(
        profile="work", profile_exists=True, model="gpt-5", provider="openai", source="api_key"))
    case("runtime_bedrock_iam_refusal", "setup.runtime_check", {}, _runtime(
        provider_configured=False, provider="bedrock", source="iam-role",
        startup_provider="bedrock", model="claude-3"))
    case("runtime_missing_credentials", "setup.runtime_check", {}, _runtime(
        credentials_present=False, provider="anthropic", source="oauth", model="claude-sonnet",
        startup_provider="anthropic", missing_credentials_suffix="access_token"))
    case("runtime_fallback_tail_blames_pin", "setup.runtime_check", {"provider": "openai"},
         _runtime(credentials_present=False, provider="openai", source="fallback",
                  startup_provider="anthropic", cfg_model_provider="groq", model="gpt-5"))
    case("runtime_unknown_profile", "setup.runtime_check", {"profile": "ghost"}, _runtime(
        profile="ghost", profile_exists=False, provider="nous"))
    case("runtime_exception_result", "setup.runtime_check", {}, _runtime(
        exception_error="resolver unavailable", exception_error_code="resolver_failed"))

    # free_tier.status — identity state, nudge fields, mint failure and pending challenge.
    case("free_active_with_notice", "free_tier.status", {}, _free(
        has_guest=True, available=True, notice_pending=True))
    case("free_active_without_notice", "free_tier.status", {}, _free(
        has_guest=True, available=True, notice_pending=False))
    case("free_claimable_mint_failure", "free_tier.status", {}, _free(
        trial_claimable=True, mint_error="portal refused", mint_error_code="rate_limited",
        mint_retryable=True, mint_retry_after=30))
    case("free_signed_out", "free_tier.status", {}, _free())
    case("free_nudges_and_challenge", "free_tier.status", {}, _free(
        has_guest=True, available=True, nudge_due_in=0, connector_nudge_due_in=120,
        challenge={"type": "browser", "url": "https://example.invalid/signin", "required": False,
                   "expires_in": 600, "message": "Verify", "attempt": 1}))

    # config.show — API key masking and the (default)/(not set)/all/str(bool) fallbacks.
    case("config_show_typical", "config.show", {}, _show(
        api_key="sk-live-abcdefgh1234", base_url="https://api.example.invalid",
        toolsets=["terminal", "web"], verbose=True))
    case("config_show_short_key", "config.show", {}, _show(api_key="abcd"))
    case("config_show_defaults", "config.show", {}, _show())
    case("config_show_multi_toolsets", "config.show", {}, _show(
        api_key="sk-another-secret-key", base_url="", toolsets=["filesystem", "web", "terminal"],
        verbose=False, max_turns_label="unlimited"))

    # model.options — explicit filter, aggregator strip, skeletons, exclusions and canonical order.
    canonical = [_canonical("nous", "Nous"), _canonical("openai", "OpenAI"),
                 _canonical("anthropic", "Anthropic"), _canonical("openrouter", "OpenRouter")]
    model_facts = _model(
        canonical_providers=canonical,
        routing_aggregators=["openrouter"],
        current_provider="openai", current_model="gpt-5",
        providers=[
            _provider("openrouter", "OpenRouter", ["gpt-5", "opus-4"], source="aggregator"),
            _provider("openai", "OpenAI", ["gpt-5"], is_user_defined=True, is_current=True,
                      explicit=True, authenticated=True),
            _provider("nous", "Nous", ["nous/welcome"], explicit=True),
        ])
    case("model_options_typical", "model.options", {}, model_facts)
    case("model_options_explicit_only", "model.options", {"explicit_only": "true"},
         model_facts)
    case("model_options_include_unconfigured", "model.options", {"include_unconfigured": True},
         _model(canonical_providers=canonical,
                providers=[_provider("openai", "OpenAI", ["gpt-5"], is_current=True)]))
    case("model_options_excluded", "model.options", {"include_unconfigured": True},
         _model(canonical_providers=canonical, excluded_providers=["Anthropic", "openrouter"],
                providers=[_provider("openai", "OpenAI", ["gpt-5"], is_current=True)]))
    case("model_options_empty", "model.options", {}, _model())

    # profiles.list — session previews default on, truthy coercion, ui_meta and empty roster.
    roster = _profiles(profiles=[
        _profile("default", is_default=True, model="openai/gpt-5", provider="openai"),
        _profile("writer", model="nous/welcome", provider="nous"),
    ])
    case("profiles_with_sessions", "profiles.list", {}, roster)
    case("profiles_without_sessions", "profiles.list", {"include_sessions": "false"}, roster)
    case("profiles_sessions_zero", "profiles.list", {"include_sessions": 0}, roster)
    case("profiles_with_ui_meta", "profiles.list", {}, _profiles(profiles=[{
        **_profile("bot", with_sessions=False),
        "ui_meta": {"hermes-bots": {"kind": "assistant"}},
        "ui_meta_revisions": {"hermes-bots": 7},
        "has_avatar": True,
    }]))
    case("profiles_empty_roster", "profiles.list", {}, _profiles())

    # plugins.list — scalar coercion, sorted set-derived servers and an empty catalog.
    case("plugins_typical", "plugins.list", {}, _plugins(
        plugins=[_plugin("browser"), _plugin("cron", version="", enabled=False, tools=0,
                                             hooks=0, commands=0, error="load failed")],
        toolsets=[_toolset("web", "Web", "Web tools"), _toolset("terminal", "Terminal", "")],
        portable_mcp_servers=["zeta", "alpha", "zeta"]))
    case("plugins_empty", "plugins.list", {}, _plugins())
    case("plugins_single_disabled", "plugins.list", {}, _plugins(
        plugins=[_plugin("radio", enabled=False, error="missing dependency")]))

    assert len(cases) >= 28, f"expected at least 28 cases, got {len(cases)}"
    assert len({row["name"] for row in cases}) == len(cases), "duplicate case names"
    by_method: dict[str, int] = {}
    for row in cases:
        by_method[row["method"]] = by_method.get(row["method"], 0) + 1
    assert set(by_method) == set(METHODS), by_method
    return cases


def build_fixture() -> dict[str, Any]:
    cases = _cases()
    covered: dict[str, set[str]] = {method: set() for method in METHODS}
    for row in cases:
        covered[row["method"]].update(row["expected"])
    for method in METHODS:
        assert covered[method] == set(EXPECTED_KEYS[method]), (
            f"{method}: verdict coverage {sorted(covered[method])} != "
            f"{sorted(EXPECTED_KEYS[method])}")
    by_method = {method: sum(row["method"] == method for row in cases) for method in METHODS}
    for decline in DECLINES:
        assert decline["method"] in METHODS
        assert decline["params"], "declines must carry non-empty params"
    return {
        "meta": {
            "methods": METHODS,
            "unknown_methods": UNKNOWN_METHODS,
            "declines": DECLINES,
            "wire_shapes": _verify_wire_shapes(),
            "sources": _SOURCES,
            "fact_keys": {method: list(keys) for method, keys in FACT_KEYS.items()},
            "expected_keys": {method: list(keys) for method, keys in EXPECTED_KEYS.items()},
            "counts": {"cases": len(cases), "by_method": by_method},
        },
        "cases": cases,
    }


def main() -> None:
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(build_fixture(), indent=2, ensure_ascii=False, sort_keys=True) + "\n",
                   encoding="utf-8")


if __name__ == "__main__":
    main()
