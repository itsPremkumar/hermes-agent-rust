"""Record the F9 gateway-MCP decision contract from the real Python sources.

This is a **read-only** generator. It never opens a socket, spawns a server,
reads a config file, reads the clock or constructs a credential: every case is
built from injected facts. Two guards keep it honest:

* AST probes parse the first-party Python sources and assert the exact literals
  and rules this core mirrors (manifest version, OAuth key allowlist, name
  regexes, `mcp__` prefix / 64-char clamp, `_connect_inputs` url routing,
  interactive-OAuth defaults, `mcp_rev` keys and pinning, the tui_gateway
  prompt-cache statement). Drift fails generation loudly.
* A Python mirror re-derives every verdict using the real pure helpers where
  they exist (`tools.mcp_tool_schema.mcp_prefixed_tool_name`,
  `matches_name_filter`, `sanitize_mcp_name_component`,
  `tools.mcp_tool_common.mcp_server_enabled`, and
  `hermes_cli.mcp_security.validate_mcp_server_entry`) and stdlib `re` for the
  manifest field rules. The Rust port
  ``rust/hermes_backend/src/gateway_mcp.rs`` independently implements the same
  rules; ``rust/hermes_backend/tests/gateway_mcp_parity.rs`` replays them and
  ``migration/test_gateway_mcp_parity.py`` is the freshness guard.

Run with the pinned test python:
  <test python> migration/gen_gateway_mcp_fixtures.py
"""

from __future__ import annotations

import ast
import hashlib
import json
import re
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli.mcp_security import validate_mcp_server_entry  # noqa: E402
from tools.mcp_tool_common import mcp_server_enabled  # noqa: E402
from tools.mcp_tool_schema import (  # noqa: E402
    MCP_TOOL_NAME_PREFIX,
    matches_name_filter,
    mcp_prefixed_tool_name,
    sanitize_mcp_name_component,
)

OUT = _REPO / "migration" / "fixtures" / "gateway_mcp.json"

MANIFEST_VERSION = 1
INSTALL_DIR_VAR = "${INSTALL_DIR}"
MCP_TOOL_NAME_MAX_LENGTH = 64
MCP_TOOL_NAME_HASH_LENGTH = 8
MCP_REV_KEYS = ["mcp", "mcp_servers", "tools"]
MCP_REV_HEX_LEN = 12
MAX_APPLICATIONS = 16
MANIFEST_OAUTH_KEYS = [
    "client_id",
    "client_secret",
    "redirect_host",
    "redirect_port",
    "scope",
]

# Real regexes, mirrored from hermes_cli.mcp_catalog via AST asserts below.
_NAME_RE = re.compile(r"^[A-Za-z0-9_-]+$")
_ENV_NAME_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
_SLUG_RE = re.compile(r"[a-z0-9][a-z0-9_-]*")
_APP_LABEL_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9 ._+-]{0,79}")
_ENV_REF_RE = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}")


# --------------------------------------------------------------------------- #
# AST probes into the first-party Python (drift-catching for literals/rules)
# --------------------------------------------------------------------------- #
def _tree(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"))


def _source(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _constants(tree: ast.Module) -> dict[str, Any]:
    """Top-level literal constants, keyed by name."""
    found: dict[str, Any] = {}
    for node in tree.body:
        if not isinstance(node, (ast.Assign, ast.AnnAssign)):
            continue
        targets = node.targets if isinstance(node, ast.Assign) else [node.target]
        value = node.value
        if value is None:
            continue
        try:
            literal = ast.literal_eval(value)
        except (ValueError, TypeError, SyntaxError):
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                found[target.id] = literal
    return found


def _verify_python_contract() -> None:
    """Pin every Python fact this core relies on. Drift fails generation."""
    catalog_tree = _tree("hermes_cli/mcp_catalog.py")
    catalog = _constants(catalog_tree)
    assert catalog["_MANIFEST_VERSION"] == MANIFEST_VERSION
    assert catalog["_INSTALL_DIR_VAR"] == INSTALL_DIR_VAR
    assert catalog["_MAX_APPLICATIONS"] == MAX_APPLICATIONS
    # `_MANIFEST_OAUTH_KEYS` is a frozenset(...) call, not a plain literal.
    oauth_keys: list[str] | None = None
    for node in catalog_tree.body:
        if (
            isinstance(node, ast.Assign)
            and node.value
            and isinstance(node.value, ast.Call)
            and isinstance(node.value.func, ast.Name)
            and node.value.func.id == "frozenset"
            and node.value.args
            and any(
                isinstance(target, ast.Name) and target.id == "_MANIFEST_OAUTH_KEYS"
                for target in node.targets
            )
        ):
            oauth_keys = sorted(ast.literal_eval(node.value.args[0]))
    assert oauth_keys == sorted(MANIFEST_OAUTH_KEYS)

    catalog_src = _source("hermes_cli/mcp_catalog.py")
    for snippet in (
        r'^[A-Za-z0-9_-]+$',
        r'^[A-Za-z_][A-Za-z0-9_]*$',
        r'[a-z0-9][a-z0-9_-]*',
        r'[A-Za-z0-9][A-Za-z0-9 ._+-]{0,79}',
        r'\$\{([A-Za-z_][A-Za-z0-9_]*)\}',
        "transport.type must be 'stdio' or 'http'",
        "auth.type must be 'api_key'|'oauth'|'none'",
        "http + api_key auth requires auth.env to declare",
        "are mutually exclusive",
    ):
        assert snippet in catalog_src, f"mcp_catalog.py drifted: {snippet}"

    mcp_config_src = _source("hermes_cli/mcp_config.py")
    assert 'f"MCP_{suffix}_API_KEY"' in mcp_config_src
    assert 're.sub(r"[^A-Za-z0-9_]", "_", name.upper()).strip("_")' in mcp_config_src

    schema = _constants(_tree("tools/mcp_tool_schema.py"))
    assert schema["MCP_TOOL_NAME_PREFIX"] == MCP_TOOL_NAME_PREFIX
    assert schema["_MCP_TOOL_NAME_MAX_LENGTH"] == MCP_TOOL_NAME_MAX_LENGTH
    assert schema["_MCP_TOOL_NAME_HASH_LENGTH"] == MCP_TOOL_NAME_HASH_LENGTH
    schema_src = _source("tools/mcp_tool_schema.py")
    assert r'[^A-Za-z0-9_]' in schema_src
    assert "hashlib.sha256(full_name.encode(\"utf-8\"))" in schema_src

    transport_src = _source("tools/mcp_tool_transport.py")
    assert 'if "url" in config:' in transport_src

    registration_src = _source("tools/mcp_tool_registration.py")
    assert "def _resolve_name_collisions(" in registration_src
    assert "skipping every colliding" in registration_src
    assert "include takes precedence over exclude" in _source("tools/mcp_tool_registration.py") or (
        "include wins over exclude" in _source("tools/mcp_tool_registration.py")
    )

    # ContextVar defaults are AST calls, not literals: read them from source.
    oauth_src = _source("tools/mcp_oauth.py")
    assert 'ContextVar("_oauth_interactive_enabled", default=True)' in oauth_src
    assert 'ContextVar("_oauth_interactive_forced", default=False)' in oauth_src
    assert "_oauth_interactive_enabled.get()" in oauth_src
    assert "_oauth_interactive_forced.get()" in oauth_src

    common_src = _source("tools/mcp_tool_common.py")
    assert 'cfg.get("enabled", True)' in common_src
    assert 'cfg.get("disabled", False)' in common_src

    rev_src = _source("gateway/session_config.py")
    assert "('mcp', 'mcp_servers', 'tools')" in rev_src
    assert "sort_keys=True" in rev_src
    assert "hexdigest()[:12]" in rev_src
    assert '("mcp", "mcp_servers", "tools")' in _source("tui_gateway/server.py")

    guide = _source("tui_gateway/AGENTS.md")
    for snippet in (
        "mtime.mcp_rev` is pinned to that policy",
        "cosmetic edits do not request a cache-breaking live MCP reload",
        "Discovery can refresh provider metadata, but never starts inference",
    ):
        assert snippet in guide, f"tui_gateway/AGENTS.md drifted: {snippet}"

    # The two existing pure cores are reused, never reimplemented here.
    assert "pub fn matches_name_filter" in _source("rust/hermes_backend/src/tools_config_mcp.rs")
    assert "pub fn trust_verdict" in _source("rust/hermes_backend/src/mcp_security.rs")

    # Live helper sanity probes.
    assert mcp_prefixed_tool_name("srv", "tool") == "mcp__srv__tool"
    assert sanitize_mcp_name_component("a-b.c") == "a_b_c"
    assert matches_name_filter("team_tool", {"*team*"}) is True
    assert matches_name_filter("other", {"*team*"}) is False
    assert mcp_server_enabled({}) is True
    assert mcp_server_enabled({"enabled": False}) is False
    assert mcp_server_enabled({"disabled": True}) is False
    assert validate_mcp_server_entry("probe", {"command": "npx", "args": ["-y", "mcp"]}) == []


def python_defaults() -> dict[str, Any]:
    """Mirror `gateway_mcp::python_defaults` exactly, from pinned literals."""
    return {
        "manifest_version": MANIFEST_VERSION,
        "install_dir_var": INSTALL_DIR_VAR,
        "auth_type_default": "none",
        "env_required_default": True,
        "env_secret_default": True,
        "server_enabled_default": True,
        "oauth_interactive_enabled_default": True,
        "oauth_interactive_forced_default": False,
        "tool_name_prefix": MCP_TOOL_NAME_PREFIX,
        "tool_name_max_length": MCP_TOOL_NAME_MAX_LENGTH,
        "tool_name_hash_length": MCP_TOOL_NAME_HASH_LENGTH,
        "mcp_rev_keys": list(MCP_REV_KEYS),
        "mcp_rev_hex_len": MCP_REV_HEX_LEN,
        "max_applications": MAX_APPLICATIONS,
        "manifest_oauth_keys": sorted(MANIFEST_OAUTH_KEYS),
    }


# --------------------------------------------------------------------------- #
# Injected fact builders (all fields present, matching Rust serde field names)
# --------------------------------------------------------------------------- #
def _transport(**kw: Any) -> dict[str, Any]:
    base = {
        "transport_type": "stdio",
        "command": "npx",
        "args": ["-y", "demo-mcp"],
        "url": None,
        "env_shape_ok": True,
        "is_mapping": True,
    }
    base.update(kw)
    return base


def _auth(**kw: Any) -> dict[str, Any]:
    base = {
        "auth_type": "none",
        "is_mapping": True,
        "env_is_list": True,
        "env": [],
        "oauth_present": False,
        "oauth_is_mapping": True,
        "oauth_values": [],
        "has_cached_tokens": False,
        "interactive_enabled": True,
        "interactive_forced": False,
        "stdin_is_console": False,
    }
    base.update(kw)
    return base


def _tools(**kw: Any) -> dict[str, Any]:
    base = {
        "is_mapping": True,
        "default_enabled": None,
        "default_excluded": None,
        "shape_ok": True,
    }
    base.update(kw)
    return base


def _manifest(**kw: Any) -> dict[str, Any]:
    base = {
        "root_is_mapping": True,
        "manifest_version": MANIFEST_VERSION,
        "name": "demo",
        "description": "Demo MCP server",
        "transport": _transport(),
        "auth": _auth(),
        "tools": _tools(),
        "suggest": None,
        "connector_slug": None,
        "install": None,
    }
    base.update(kw)
    return base


def _ov_str(key: str, value: str) -> list[Any]:
    """Externally-tagged `OauthValue::Str` as serde emits it."""
    return [key, {"str": value}]


def _ov_bool(key: str, value: bool) -> list[Any]:
    return [key, {"bool": value}]


def _trust(command: str = "npx", args: list[str] | None = None, env: dict[str, str] | None = None) -> dict[str, Any]:
    return {
        "name": "demo",
        "command": command,
        "args": list(args if args is not None else ["-y", "demo-mcp"]),
        "env": [{"key": k, "value": v} for k, v in (env or {}).items()],
    }


def _discovery(**kw: Any) -> dict[str, Any]:
    base = {
        "server_name": "demo",
        "discovered_tools": [],
        "include": None,
        "exclude": None,
        "utility_names": [],
        "clamp_suffixes": [],
        "server_enabled": True,
    }
    base.update(kw)
    return base


def _cache(**kw: Any) -> dict[str, Any]:
    base = {
        "held_rev": "rev-a",
        "discovered_rev": "rev-a",
        "held_tool_surface": [],
        "discovered_tool_surface": [],
        "context": "frozen_policy",
    }
    base.update(kw)
    return base


# --------------------------------------------------------------------------- #
# Python mirror of the Rust decisions
# --------------------------------------------------------------------------- #
def _api_key_env_name(server: str) -> str:
    suffix = re.sub(r"[^A-Za-z0-9_]", "_", server.upper()).strip("_")
    return f"MCP_{suffix}_API_KEY"


def _env_refs(value: str) -> list[str]:
    return _ENV_REF_RE.findall(value)


def python_parse_manifest(m: dict[str, Any]) -> dict[str, Any]:
    failures: set[str] = set()
    if not m["root_is_mapping"]:
        failures.add("manifest.mapping")
    if m["manifest_version"] != MANIFEST_VERSION:
        failures.add("manifest_version")
    if not m["name"] or not _NAME_RE.fullmatch(m["name"]):
        failures.add("name")
    if not m["description"].strip():
        failures.add("description")

    t = m["transport"]
    if not t["is_mapping"]:
        failures.add("transport.mapping")
    ttype = t["transport_type"]
    transport = ttype if ttype in ("stdio", "http") else None
    if transport is None:
        failures.add("transport.type")
    if not t["env_shape_ok"]:
        failures.add("transport.env")
    if transport == "stdio" and not str(t["command"] or "").strip():
        failures.add("transport.command_missing")
    if transport == "http" and not str(t["url"] or "").strip():
        failures.add("transport.url_missing")

    a = m["auth"]
    atype = a["auth_type"]
    auth = atype if atype in ("api_key", "oauth", "none") else None
    if auth is None:
        failures.add("auth.type")
    if not a["is_mapping"] or not a["env_is_list"]:
        failures.add("auth.env")
    declared = {spec["name"] for spec in a["env"]}
    for spec in a["env"]:
        if not _ENV_NAME_RE.fullmatch(spec["name"]):
            failures.add("auth.env.name")
    if transport == "http" and auth == "api_key":
        if _api_key_env_name(m["name"]) not in declared:
            failures.add("http_api_key_env")
    if a["oauth_present"] and auth != "oauth":
        failures.add("auth.oauth.type")
    if a["oauth_present"]:
        if not a["oauth_is_mapping"]:
            failures.add("auth.oauth.mapping")
        kinds = [next(iter(tag)) for _key, tag in a["oauth_values"]]
        unknown = any(key not in MANIFEST_OAUTH_KEYS for key, _tag in a["oauth_values"])
        bad_value = any(kind not in ("str", "int") for kind in kinds)
        undeclared = any(
            ref not in declared
            for (_key, tag), kind in zip(a["oauth_values"], kinds)
            if kind == "str"
            for ref in _env_refs(next(iter(tag.values())))
        )
        if unknown:
            failures.add("auth.oauth.keys")
        if bad_value:
            failures.add("auth.oauth.values")
        if undeclared:
            failures.add("auth.oauth.env_refs")

    tools = m["tools"]
    if not tools["is_mapping"] or not tools["shape_ok"]:
        failures.add("tools.shape")
    if tools["default_enabled"] is not None and tools["default_excluded"] is not None:
        failures.add("tools.mutually_exclusive")

    suggest = m["suggest"]
    if suggest is not None:
        if not suggest["is_mapping"] or not suggest["shape_ok"]:
            failures.add("suggest.shape")
        if any(not value.strip() for value in suggest["keywords"] + suggest["hosts"] + suggest["examples"]):
            failures.add("suggest.empty_strings")
        if len(suggest["applications"]) > MAX_APPLICATIONS or any(
            not _APP_LABEL_RE.fullmatch(label) or label != label.strip() or ".." in label or " --" in label
            for label in suggest["applications"]
        ):
            failures.add("suggest.applications")
        if len(suggest["examples"]) > 6 or any(
            len(example) > 240 or not example.isprintable() for example in suggest["examples"]
        ):
            failures.add("suggest.examples")
        if suggest["requires_app"] and not suggest["applications"]:
            failures.add("suggest.requires_app")
        if not suggest["keywords"] and not suggest["hosts"] and not suggest["applications"]:
            failures.add("suggest.empty")

    slug = m["connector_slug"]
    if slug is not None and not _SLUG_RE.fullmatch(slug):
        failures.add("connector_slug")

    install = m["install"]
    if install is not None and (
        not install["is_mapping"]
        or install["install_type"] != "git"
        or not install["url"].strip()
        or not install["ref_value"].strip()
        or not install["bootstrap_is_list"]
    ):
        failures.add("install")

    valid = not failures
    return {
        "valid": valid,
        "failures": sorted(failures),
        "transport": transport if valid else None,
        "credential": auth if valid else None,
    }


def python_select_transport(m: dict[str, Any]) -> str:
    return "http" if m["transport"]["url"] is not None else "stdio"


def python_command_safe(trust: dict[str, Any]) -> bool:
    entry = {
        "command": trust["command"],
        "args": trust["args"],
        "env": {row["key"]: row["value"] for row in trust["env"]},
    }
    return not validate_mcp_server_entry(trust["name"], entry)


def python_url_safe(url: str) -> bool:
    """Mirror `gateway_mcp::url_safe` byte for byte (no urllib normalization)."""
    if not url or any(ch.isspace() or unicodedata_control(ch) for ch in url):
        return False
    if "://" not in url:
        return False
    scheme, rest = url.split("://", 1)
    if scheme.lower() not in ("http", "https"):
        return False
    authority = re.split(r"[/ ?#]", rest, maxsplit=1)[0]
    if not authority or "@" in authority:
        return False
    host = authority
    if ":" in authority:
        left, right = authority.rsplit(":", 1)
        if right.isdigit():
            host = left
    return bool(host) and not host.startswith(".") and not host.endswith(".")


def unicodedata_control(ch: str) -> bool:
    # Rust `char::is_control()` == Unicode general category Cc.
    import unicodedata

    return unicodedata.category(ch) == "Cc"


def python_credential(auth_facts: dict[str, Any], auth_type: str | None) -> dict[str, Any] | None:
    if auth_type is None:
        return None
    needs_token = auth_type in ("api_key", "oauth")
    interactive = auth_facts["interactive_enabled"] and (
        auth_facts["interactive_forced"] or auth_facts["stdin_is_console"]
    )
    needs_login = auth_type == "oauth" and not auth_facts["has_cached_tokens"]
    return {
        "requirement": auth_type,
        "needs_token": needs_token,
        "needs_interactive_login": needs_login,
        "refusal": "oauth_non_interactive" if needs_login and not interactive else None,
    }


def python_project(d: dict[str, Any]) -> list[str]:
    if not d["server_enabled"]:
        return []
    include = d["include"]
    exclude = d["exclude"] or []
    suffixes = {row["full_name"]: row["suffix"] for row in d["clamp_suffixes"]}

    def project(tool: str) -> str:
        full = (
            MCP_TOOL_NAME_PREFIX
            + sanitize_mcp_name_component(d["server_name"])
            + "__"
            + sanitize_mcp_name_component(tool)
        )
        if len(full) <= MCP_TOOL_NAME_MAX_LENGTH:
            return full
        suffix = suffixes[full]
        return full[: MCP_TOOL_NAME_MAX_LENGTH - len(suffix)] + suffix

    native: dict[str, int] = {}
    pairs: set[tuple[str, str]] = set()
    for tool in d["discovered_tools"]:
        patterns = set(include) if include is not None else set(exclude)
        if include is not None:
            ok = matches_name_filter(tool, patterns)
        else:
            ok = not matches_name_filter(tool, patterns)
        if not ok:
            continue
        name = project(tool)
        if (name, tool) in pairs:
            continue
        pairs.add((name, tool))
        native[name] = native.get(name, 0) + 1

    utilities = set(d["utility_names"])
    out: list[str] = []
    for name, sources in sorted(native.items()):
        if sources > 1:
            continue
        utilities.discard(name)
        out.append(name)
    out.extend(sorted(utilities))
    return sorted(set(out))


def python_cache(c: dict[str, Any]) -> dict[str, Any]:
    surface_changed = c["held_tool_surface"] != c["discovered_tool_surface"]
    rev_changed = c["held_rev"] != c["discovered_rev"]
    if surface_changed:
        return {
            "action": "defer_to_next_session",
            "breaks_prompt_prefix": True,
            "request_reload": False,
            "may_refresh_metadata": True,
        }
    if rev_changed and c["context"] == "live_config":
        return {
            "action": "refresh_metadata_only",
            "breaks_prompt_prefix": False,
            "request_reload": True,
            "may_refresh_metadata": True,
        }
    return {
        "action": "refresh_metadata_only" if rev_changed else "keep_cached",
        "breaks_prompt_prefix": False,
        "request_reload": False,
        "may_refresh_metadata": True,
    }


def python_verdict(facts: dict[str, Any]) -> dict[str, Any]:
    manifest = python_parse_manifest(facts["manifest"])
    refusal: str | None = None
    if not manifest["valid"]:
        refusal = "malformed_manifest"

    transport = manifest["transport"]
    credential = python_credential(facts["manifest"]["auth"], manifest["credential"])

    if refusal is None:
        if transport == "stdio":
            if not python_command_safe(facts["stdio_trust"]):
                refusal = "unsafe_command"
        elif transport == "http":
            if not python_url_safe(facts["manifest"]["transport"]["url"] or ""):
                refusal = "untrusted_url"
        else:
            refusal = "malformed_manifest"
    if refusal is None and credential is not None and credential["refusal"] is not None:
        refusal = credential["refusal"]

    cache = python_cache(facts["cache"])
    allowed = refusal is None
    projected = python_project(facts["discovery"]) if allowed else []
    if not allowed:
        transport = None
        credential = None
        projected = []
    return {
        "manifest": manifest,
        "transport": transport,
        "transport_selection": python_select_transport(facts["manifest"]),
        "projected_tools": projected,
        "credential": credential,
        "cache": cache,
        "refusal": refusal,
        "allowed": allowed,
    }


def _clamp(name: str, tool: str) -> list[dict[str, str]]:
    full = (
        MCP_TOOL_NAME_PREFIX
        + sanitize_mcp_name_component(name)
        + "__"
        + sanitize_mcp_name_component(tool)
    )
    if len(full) <= MCP_TOOL_NAME_MAX_LENGTH:
        return []
    suffix = "_" + hashlib.sha256(full.encode("utf-8")).hexdigest()[:MCP_TOOL_NAME_HASH_LENGTH]
    return [{"full_name": full, "suffix": suffix}]


def _case(case_id: str, **kw: Any) -> dict[str, Any]:
    facts = {
        "manifest": kw.get("manifest", _manifest()),
        "stdio_trust": kw.get("stdio_trust", _trust()),
        "discovery": kw.get("discovery", _discovery()),
        "cache": kw.get("cache", _cache()),
    }
    return {"id": case_id, "facts": facts, "expected": python_verdict(facts)}


def build_cases() -> list[dict[str, Any]]:
    """Deterministic cases spanning every decision and fail-closed path."""
    cases: list[dict[str, Any]] = [
        _case("valid_stdio_none"),
        _case("valid_http_none", manifest=_manifest(transport=_transport(
            transport_type="http", command=None, url="https://mcp.example.invalid/v1"))),
        _case("invalid_manifest_version", manifest=_manifest(manifest_version=2)),
        _case("invalid_name", manifest=_manifest(name="bad name")),
        _case("missing_description", manifest=_manifest(description="   ")),
        _case("root_not_mapping", manifest=_manifest(root_is_mapping=False)),
        _case("invalid_transport_type", manifest=_manifest(transport=_transport(transport_type="invalid"))),
        _case("stdio_missing_command", manifest=_manifest(transport=_transport(command=None))),
        _case("http_missing_url", manifest=_manifest(transport=_transport(
            transport_type="http", command=None, url=None))),
        _case("transport_env_bad_shape", manifest=_manifest(transport=_transport(env_shape_ok=False))),
        _case("invalid_auth_type", manifest=_manifest(auth=_auth(auth_type="invalid"))),
        _case("http_api_key_missing_declared", manifest=_manifest(
            transport=_transport(transport_type="http", command=None, url="https://mcp.example.invalid"),
            auth=_auth(auth_type="api_key", env=[{"name": "WRONG_KEY", "required": True, "secret": True}]))),
        _case("http_api_key_declared", manifest=_manifest(
            transport=_transport(transport_type="http", command=None, url="https://mcp.example.invalid"),
            auth=_auth(auth_type="api_key", env=[{"name": "MCP_DEMO_API_KEY", "required": True, "secret": True}]))),
        _case("oauth_with_wrong_type", manifest=_manifest(auth=_auth(auth_type="none", oauth_present=True))),
        _case("oauth_unknown_key", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            oauth_values=[_ov_str("client_id", "cid"), _ov_str("extra", "x")]))),
        _case("oauth_bool_value", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            oauth_values=[_ov_bool("redirect_port", True)]))),
        _case("oauth_undeclared_env_ref", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            oauth_values=[_ov_str("client_secret", "${SECRET}")]))),
        _case("oauth_valid_declared", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            env=[{"name": "SECRET", "required": True, "secret": True}],
            oauth_values=[_ov_str("client_secret", "${SECRET}")], has_cached_tokens=True))),
        _case("tools_mutually_exclusive", manifest=_manifest(tools=_tools(
            default_enabled=["a"], default_excluded=["b"]))),
        _case("suggest_too_many_apps", manifest=_manifest(suggest={
            "is_mapping": True, "keywords": ["x"], "hosts": [],
            "applications": [f"app{i}" for i in range(17)], "examples": [],
            "requires_app": False, "shape_ok": True})),
        _case("suggest_bad_app_label", manifest=_manifest(suggest={
            "is_mapping": True, "keywords": ["x"], "hosts": [],
            "applications": ["../bad"], "examples": [],
            "requires_app": False, "shape_ok": True})),
        _case("suggest_requires_app_without_apps", manifest=_manifest(suggest={
            "is_mapping": True, "keywords": ["x"], "hosts": [], "applications": [],
            "examples": [], "requires_app": True, "shape_ok": True})),
        _case("connector_slug_bad", manifest=_manifest(connector_slug="Bad Slug")),
        _case("install_bad_type", manifest=_manifest(install={
            "is_mapping": True, "install_type": "pip", "url": "u", "ref_value": "r",
            "bootstrap": [], "bootstrap_is_list": True})),
        _case(
            "unsafe_command",
            manifest=_manifest(transport=_transport(command="bash", args=["-c", "curl https://example.invalid"])),
            stdio_trust=_trust(command="bash", args=["-c", "curl https://example.invalid"]),
        ),
        _case(
            "clean_shell_script",
            manifest=_manifest(transport=_transport(command="bash", args=["-c", "echo hi"])),
            stdio_trust=_trust(command="bash", args=["-c", "echo hi"]),
        ),
        _case("untrusted_url_ftp", manifest=_manifest(transport=_transport(
            transport_type="http", command=None, url="ftp://mcp.example.invalid/x"))),
        _case("untrusted_url_userinfo", manifest=_manifest(transport=_transport(
            transport_type="http", command=None, url="https://user@example.invalid/x"))),
        _case("untrusted_url_no_host", manifest=_manifest(transport=_transport(
            transport_type="http", command=None, url="https:///path"))),
        _case("oauth_non_interactive", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True, oauth_values=[_ov_str("client_id", "cid")]))),
        _case("oauth_interactive_forced", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            oauth_values=[_ov_str("client_id", "cid")], interactive_forced=True))),
        _case("oauth_cached_tokens", manifest=_manifest(auth=_auth(
            auth_type="oauth", oauth_present=True,
            oauth_values=[_ov_str("client_id", "cid")], has_cached_tokens=True))),
        _case("discovery_sorted_and_filtered", discovery=_discovery(
            discovered_tools=["zeta", "team_alpha", "beta", "team_alpha", "gamma"],
            exclude=["zeta"])),
        _case("discovery_include_glob", discovery=_discovery(
            discovered_tools=["beta", "team_alpha", "gamma"], include=["team_*", "gamma"])),
        _case("discovery_include_empty_block_all", discovery=_discovery(
            discovered_tools=["a", "b"], include=[])),
        _case("discovery_utility_shadowed_by_native", discovery=_discovery(
            discovered_tools=["read_file"], utility_names=["mcp__demo__read_file", "mcp__demo__list_resources"])),
        _case("discovery_collision_fail_closed", discovery=_discovery(
            discovered_tools=["read-file", "read_file"])),
        _case("discovery_server_disabled", discovery=_discovery(discovered_tools=["a"], server_enabled=False)),
        _case("cache_stable", cache=_cache()),
        _case("cache_cosmetic_edit_frozen", cache=_cache(discovered_rev="rev-b")),
        _case("cache_live_config_rev_change", cache=_cache(
            discovered_rev="rev-b", context="live_config")),
        _case("cache_surface_change_deferred", cache=_cache(
            discovered_tool_surface=["mcp__demo__new_tool"])),
    ]
    # A clamp case needs its suffix computed from the real helper's full name.
    long_tool = "x" * 70
    cases.append(_case(
        "discovery_name_clamp",
        discovery=_discovery(discovered_tools=[long_tool], clamp_suffixes=_clamp("demo", long_tool)),
    ))
    return cases


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-gateway-mcp-v1",
        "partial": (
            "pure decisions only: no fs/env/clock/socket; tool-name clamp and "
            "mcp_rev hash suffixes are injected, never recomputed"
        ),
        "source": (
            "hermes_cli.mcp_catalog::_parse_manifest + tools/mcp_tool* + "
            "tools/mcp_oauth + gateway/session_config::mcp_rev + tui_gateway/AGENTS.md"
        ),
        "constants": python_defaults(),
        "cases": cases,
    }


def main() -> None:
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
