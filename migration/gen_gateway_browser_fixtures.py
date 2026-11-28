"""Record deterministic **browser/CDP safety** pure decisions for the Rust gateway.

This is a decision core, not a browser. Every decision below is a verbatim mirror of real
Python/TypeScript fact-derivations, read with :mod:`ast` (plus text asserts for the two Markdown
contracts and the TypeScript desktop files) from the pinned sources. No import of the runtime, no
socket, CDP endpoint, filesystem, clock, env var, config, user home or popup is touched:

* ``tools/browser_cdp_tool.py`` — ``_browser_cdp_private_guard`` / ``_current_page_private_url`` and
  the CDP method allowlists (``_CDP_PRIVATE_PAGE_ALLOWED_METHODS``, ``_ORIGINLESS_PAGE_PREFIXES``,
  ``_METHOD_PARAM_GUARDS``, ``_CDP_NON_FETCHING_METHODS``).
* ``tools/browser_url_policy.py`` — ``evaluate_url_safety`` / ``url_blocked`` / ``eval_ssrf_guard_active``
  ordered floors and the private-host suffixes.
* ``tools/url_safety.py`` — ``is_always_blocked_url`` / ``is_safe_url`` scheme, host, authority-ambiguity
  and resolved-IP gates. DNS answers and config toggles arrive as injected facts; this module performs
  no resolution and reuses (never duplicates) the declared constants.
* ``tools/browser_use_cli.py`` — ``_code_url_verdict``'s one-pass rule, session-name and URL-literal
  patterns, and the exec timeout clamp.
* ``tools/browser_launcher.py`` — the ephemeral-profile root, private-dir mode bits, parent-first
  teardown and launch-record identity facts.
* ``tools/browser_session_lifecycle.py`` — ``cleanup_single_session`` / ``release_session_backend``
  teardown ORDER (supervisor before backend, cloud before browser).
* ``apps/desktop/AGENTS.md`` + ``apps/desktop/ENGINEERING.md`` + ``electron/window-open-policy.ts`` +
  ``electron/preview-guest-preload.ts`` + ``src/lib/preview-external.ts`` — GHSA-9f4c-93c8-jc8g:
  ``setWindowOpenHandler`` denies everything, no ``allowpopups``, guest ``target="_blank"`` only through
  the ``persist:hermes-preview`` trusted-click bridge, ``http:``/``https:`` only, no ``file:``.

Field lists and constants are read with :mod:`ast` from those real sources; import-time assertions fail
fixture generation on drift. Case inputs are injected facts; ``expected`` values are the mirrors' results.
Rust replay: ``rust/hermes_backend/tests/gateway_browser_parity.rs``;
Python freshness guard: ``migration/test_gateway_browser_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_browser_fixtures.py
"""

from __future__ import annotations

import ast
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CDP_TOOL = _REPO / "tools" / "browser_cdp_tool.py"
_URL_POLICY = _REPO / "tools" / "browser_url_policy.py"
_URL_SAFETY = _REPO / "tools" / "url_safety.py"
_USE_CLI = _REPO / "tools" / "browser_use_cli.py"
_LAUNCHER = _REPO / "tools" / "browser_launcher.py"
_LIFECYCLE = _REPO / "tools" / "browser_session_lifecycle.py"
_DESKTOP_AGENTS = _REPO / "apps" / "desktop" / "AGENTS.md"
_DESKTOP_ENG = _REPO / "apps" / "desktop" / "ENGINEERING.md"
_WINDOW_POLICY = _REPO / "apps" / "desktop" / "electron" / "window-open-policy.ts"
_GUEST_PRELOAD = _REPO / "apps" / "desktop" / "electron" / "preview-guest-preload.ts"
_PRELOAD_ENTRY = _REPO / "apps" / "desktop" / "electron" / "preview-guest-preload-entry.ts"
_PREVIEW_EXTERNAL = _REPO / "apps" / "desktop" / "src" / "lib" / "preview-external.ts"
_MAIN_TS = _REPO / "apps" / "desktop" / "electron" / "main.ts"
_OUT = _REPO / "migration" / "fixtures" / "gateway_browser.json"

KINDS = (
    "cdp_target", "url_safety", "cdp_call", "open_external",
    "guest_containment", "download", "teardown",
)

# --------------------------------------------------------------------------- #
# Read real shapes / constants (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _assignment(path: Path, name: str) -> ast.expr:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is not None and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return value
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _literal_assign(path: Path, name: str) -> Any:
    """Evaluate a plain literal assignment (str/int/tuple/set/dict) without importing."""
    return ast.literal_eval(_assignment(path, name))


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not (isinstance(value, ast.Call) and isinstance(value.func, ast.Name)
            and value.func.id == "frozenset" and value.args):
        raise AssertionError(f"{path.name}: {name} is not a frozenset literal")
    arg = value.args[0]
    if not isinstance(arg, (ast.Set, ast.Tuple, ast.List)):
        raise AssertionError(f"{path.name}: {name} frozenset has no literal argument")
    values = [e.value for e in arg.elts
              if isinstance(e, ast.Constant) and isinstance(e.value, str)]
    return tuple(sorted(values))


def _dict_keys(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return tuple(k.value for k in value.keys
                 if isinstance(k, ast.Constant) and isinstance(k.value, str))


def _network_literal(path: Path, name: str) -> tuple[str, ...]:
    """String CIDRs from either a literal tuple or ``tuple(ip_network(n) for n in (...))``."""
    value = _assignment(path, name)
    if isinstance(value, (ast.Tuple, ast.List)) and all(isinstance(e, ast.Constant) for e in value.elts):
        return tuple(e.value for e in value.elts)
    if (isinstance(value, ast.Call) and isinstance(value.func, ast.Name)
            and value.func.id == "tuple" and value.args
            and isinstance(value.args[0], (ast.GeneratorExp, ast.ListComp))):
        iterable = value.args[0].generators[0].iter
        if isinstance(iterable, (ast.Tuple, ast.List, ast.Set)):
            return tuple(e.value for e in iterable.elts
                         if isinstance(e, ast.Constant) and isinstance(e.value, str))
    raise AssertionError(f"{path.name}: {name} has no literal CIDR tuple")


def _ip_network_call(path: Path, name: str) -> str:
    value = _assignment(path, name)
    if isinstance(value, ast.Call) and value.args and isinstance(value.args[0], ast.Constant):
        raw = value.args[0].value
        if isinstance(raw, str):
            return raw
    raise AssertionError(f"{path.name}: {name} is not an ip_network(str) call")


def _re_pattern(path: Path, name: str) -> str:
    value = _assignment(path, name)
    if (isinstance(value, ast.Call) and isinstance(value.func, ast.Attribute)
            and value.func.attr == "compile" and value.args
            and isinstance(value.args[0], ast.Constant)
            and isinstance(value.args[0].value, str)):
        return value.args[0].value
    raise AssertionError(f"{path.name}: {name} is not a re.compile(str) call")


def _func(path: Path, name: str) -> ast.FunctionDef:
    for node in _tree(path).body:
        if isinstance(node, ast.FunctionDef) and node.name == name:
            return node
    raise AssertionError(f"{path.name}: function {name} not found")


def _path_suffix_strings(path: Path, name: str) -> tuple[str, ...]:
    """String literals of a ``Path(home) / "a" / "b" / ...`` return expression."""
    for sub in ast.walk(_func(path, name)):
        if isinstance(sub, ast.Return) and sub.value is not None:
            constants = [c for c in ast.walk(sub.value)
                         if isinstance(c, ast.Constant) and isinstance(c.value, str)]
            if constants:
                # ast.walk is breadth-first: restore source order along the ``/`` chain.
                constants.sort(key=lambda c: (c.lineno, c.col_offset))
                return tuple(c.value for c in constants)
    raise AssertionError(f"{path.name}: {name} has no path-literal return")


def _int_constants(path: Path, name: str) -> tuple[int, ...]:
    node = _func(path, name)
    return tuple(sorted({c.value for c in ast.walk(node)
                         if isinstance(c, ast.Constant)
                         and isinstance(c.value, int) and not isinstance(c.value, bool)}))


def _call_names(path: Path, name: str) -> tuple[str, ...]:
    """Call names in source order inside one function (teardown ORDER facts)."""
    calls: list[tuple[int, int, str]] = []
    for sub in ast.walk(_func(path, name)):
        if isinstance(sub, ast.Call):
            func = sub.func
            called = (func.id if isinstance(func, ast.Name)
                      else func.attr if isinstance(func, ast.Attribute) else "")
            if called:
                calls.append((sub.lineno, sub.col_offset, called))
    return tuple(name for _, _, name in sorted(calls))


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


# Pinned constants — mirrors asserted against the real sources at import time.
CDP_PRIVATE_PAGE_ALLOWED_METHODS = tuple(sorted(_literal_assign(_CDP_TOOL, "_CDP_PRIVATE_PAGE_ALLOWED_METHODS")))
ORIGINLESS_PAGE_PREFIXES = tuple(_literal_assign(_CDP_TOOL, "_ORIGINLESS_PAGE_PREFIXES"))
INTERNAL_TARGET_PREFIXES = ORIGINLESS_PAGE_PREFIXES + ("file:",)
PAGE_URL_UNVERIFIED = _literal_assign(_CDP_TOOL, "_PAGE_URL_UNVERIFIED")
METHOD_PARAM_GUARDS = _dict_keys(_CDP_TOOL, "_METHOD_PARAM_GUARDS")
CDP_NON_FETCHING_METHODS = tuple(sorted(_frozenset_literal(_CDP_TOOL, "_CDP_NON_FETCHING_METHODS")))
TEXT_INPUT_METHOD_PREFIX = _literal_assign(_CDP_TOOL, "_TEXT_INPUT_METHOD_PREFIX")
CDP_DOCS_URL = _literal_assign(_CDP_TOOL, "CDP_DOCS_URL")

HTTP_SCHEMES = _frozenset_literal(_URL_SAFETY, "_HTTP_SCHEMES")
BLOCKED_HOSTNAMES = _frozenset_literal(_URL_SAFETY, "_BLOCKED_HOSTNAMES")
METADATA_V4 = tuple(_literal_assign(_URL_SAFETY, "_METADATA_V4"))
ALWAYS_BLOCKED_NETWORKS = _network_literal(_URL_SAFETY, "_ALWAYS_BLOCKED_NETWORKS")
BLOCKED_IPV6_SPECIAL_USE_NETWORKS = _network_literal(_URL_SAFETY, "_BLOCKED_IPV6_SPECIAL_USE_NETWORKS")
CGNAT_NETWORK = _ip_network_call(_URL_SAFETY, "_CGNAT_NETWORK")
TRUSTED_PRIVATE_IP_HOSTS = _frozenset_literal(_URL_SAFETY, "_TRUSTED_PRIVATE_IP_HOSTS")
MAX_SSRF_CONNECT_IPS = _literal_assign(_URL_SAFETY, "_MAX_SSRF_CONNECT_IPS")
PRIVATE_HOST_SUFFIXES = tuple(_literal_assign(_URL_POLICY, "_PRIVATE_HOST_SUFFIXES"))
POLICY_CGNAT = _ip_network_call(_URL_POLICY, "_CGNAT")

DEFAULT_TIMEOUT_S = _literal_assign(_USE_CLI, "_DEFAULT_TIMEOUT_S")
MIN_TIMEOUT_S = _literal_assign(_USE_CLI, "_MIN_TIMEOUT_S")
MAX_TIMEOUT_S = _literal_assign(_USE_CLI, "_MAX_TIMEOUT_S")
SESSION_NAME_RE = _re_pattern(_USE_CLI, "_SESSION_RE")
URL_LITERAL_RE = _re_pattern(_USE_CLI, "_URL_RE")

DEVTOOLS_FILE = _literal_assign(_LAUNCHER, "_DEVTOOLS_FILE")
SANDBOX_BYPASS_ARGS = tuple(_literal_assign(_LAUNCHER, "CHROMIUM_SANDBOX_BYPASS_ARGS"))
EPHEMERAL_ROOT_PARTS = _path_suffix_strings(_LAUNCHER, "_ephemeral_root")
PRIVATE_DIR_MODE_BITS = tuple(sorted(
    set(_int_constants(_LAUNCHER, "_is_private_dir"))
    | set(_int_constants(_LAUNCHER, "_private_dir"))))

# Desktop GHSA contract (TypeScript + Markdown text, not Python AST).
DESKTOP_AGENTS = _text(_DESKTOP_AGENTS)
DESKTOP_ENG = _text(_DESKTOP_ENG)
WINDOW_POLICY_TS = _text(_WINDOW_POLICY)
GUEST_PRELOAD_TS = _text(_GUEST_PRELOAD)
PRELOAD_ENTRY_TS = _text(_PRELOAD_ENTRY)
PREVIEW_EXTERNAL_TS = _text(_PREVIEW_EXTERNAL)
MAIN_TS = _text(_MAIN_TS)

ADVISORY = "GHSA-9f4c-93c8-jc8g"
PREVIEW_GUEST_PARTITION = "persist:hermes-preview"
PREVIEW_EXTERNAL_CHANNEL = re.search(
    r"PREVIEW_EXTERNAL_CHANNEL\s*=\s*'([^']+)'", PREVIEW_EXTERNAL_TS).group(1)
PREVIEW_EXTERNAL_SCHEMES = tuple(re.findall(
    r"protocol\s*===\s*'(https?:)'", PREVIEW_EXTERNAL_TS))
OPEN_EXTERNAL_CHANNEL = "hermes:openExternal"
CDP_TIMEOUT_MIN_S, CDP_TIMEOUT_MAX_S = 1.0, 300.0

# Import-time drift assertions: mirrors must equal the real pinned source.
assert HTTP_SCHEMES == ("http", "https")
assert BLOCKED_HOSTNAMES == ("metadata.goog", "metadata.google.internal")
assert POLICY_CGNAT == CGNAT_NETWORK == "100.64.0.0/10"
assert METADATA_V4 == (
    "169.254.169.254", "169.254.170.2", "169.254.169.253", "100.100.100.200")
assert ALWAYS_BLOCKED_NETWORKS == ("169.254.0.0/16", "::ffff:169.254.0.0/112")
assert BLOCKED_IPV6_SPECIAL_USE_NETWORKS == (
    "100::/64", "2001:2::/48", "2001:20::/28", "fec0::/10")
assert TRUSTED_PRIVATE_IP_HOSTS == ("multimedia.nt.qq.com.cn",)
assert MAX_SSRF_CONNECT_IPS == 8
assert PRIVATE_HOST_SUFFIXES == (".localhost", ".local", ".lan", ".internal")
assert METHOD_PARAM_GUARDS == ("Page.navigate", "Target.createTarget", "Runtime.evaluate")
assert TEXT_INPUT_METHOD_PREFIX == "Input."
assert "Browser.getVersion" in CDP_PRIVATE_PAGE_ALLOWED_METHODS
assert "Runtime.evaluate" not in CDP_PRIVATE_PAGE_ALLOWED_METHODS
assert ORIGINLESS_PAGE_PREFIXES == (
    "about:", "chrome:", "chrome-untrusted:", "chrome-search:", "devtools:", "edge:", "brave:")
assert "file:" not in ORIGINLESS_PAGE_PREFIXES and "file:" in INTERNAL_TARGET_PREFIXES
assert PAGE_URL_UNVERIFIED == "<unverified>"
assert CDP_DOCS_URL == "https://chromedevtools.github.io/devtools-protocol/"
assert (DEFAULT_TIMEOUT_S, MIN_TIMEOUT_S, MAX_TIMEOUT_S) == (300, 5, 1800)
assert SESSION_NAME_RE == r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$"
assert URL_LITERAL_RE == r"https?://[^\s'\"\\)]+"
assert DEVTOOLS_FILE == "DevToolsActivePort"
assert SANDBOX_BYPASS_ARGS == ("--no-sandbox", "--disable-dev-shm-usage")
assert EPHEMERAL_ROOT_PARTS == ("cache", "browser", "chromium")
assert set(PRIVATE_DIR_MODE_BITS) == {0o022, 0o700}
assert "max(1.0, min(safe_timeout, 300.0))" in _text(_CDP_TOOL)
assert _call_names(_LIFECYCLE, "cleanup_single_session").index(
    "stop_cdp_supervisor") < _call_names(_LIFECYCLE, "cleanup_single_session").index("pop")
assert "release_session_backend" in _call_names(_LIFECYCLE, "cleanup_single_session")
assert _call_names(_LIFECYCLE, "release_session_backend").index(
    "_close_cloud_session") < _call_names(_LIFECYCLE, "release_session_backend").index("stop_browser")
assert "session_has_expired" in [n.name for n in _tree(_LIFECYCLE).body
                                 if isinstance(n, ast.FunctionDef)]

# The advisory's three gates must still be present in the desktop sources.
assert ADVISORY in DESKTOP_AGENTS and ADVISORY in DESKTOP_ENG and ADVISORY in WINDOW_POLICY_TS
assert "`setWindowOpenHandler` denies everything" in DESKTOP_AGENTS
assert "no `allowpopups`" in DESKTOP_AGENTS
assert PREVIEW_GUEST_PARTITION in DESKTOP_AGENTS and PREVIEW_GUEST_PARTITION in DESKTOP_ENG
assert "`http:`/`https:` only" in DESKTOP_AGENTS
assert "return { action: 'deny' }" in WINDOW_POLICY_TS
assert "createWindowOpenHandler" in WINDOW_POLICY_TS
assert "event.isTrusted !== true" in GUEST_PRELOAD_TS
assert "event.button ?? 0) !== 0" in GUEST_PRELOAD_TS
assert "closest('a[target=\"_blank\"]')" in GUEST_PRELOAD_TS
assert "ipcRenderer.sendToHost" in PRELOAD_ENTRY_TS
assert PREVIEW_EXTERNAL_SCHEMES == ("https:", "http:")
assert PREVIEW_EXTERNAL_CHANNEL == "preview-open-external"
assert f"ipcMain.handle('{OPEN_EXTERNAL_CHANNEL}'" in MAIN_TS
assert "file:" in DESKTOP_ENG and "shell.openPath" in DESKTOP_ENG

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `BrowserSafetyFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "endpoint",
    "ct_targets", "ct_target_id", "ct_verified", "ct_blocked_urls",
    "us_url", "us_scheme", "us_host", "us_authority_reason", "us_floor_reason",
    "us_ips_always_blocked", "us_ips_private", "us_ips_fake", "us_allow_private",
    "us_trusted_host", "us_dns_ok", "us_is_ip_literal", "us_proxy", "us_secret",
    "us_policy_error", "us_auto_local",
    "cc_method", "cc_urls", "cc_probe_urls", "cc_metadata_urls", "cc_blocked_urls",
    "cc_guard_active", "cc_endpoint_valid", "cc_private_page_url",
    "oe_protocol", "oe_url", "oe_trusted", "oe_button", "oe_anchor_target_blank",
    "oe_partition", "oe_via_preload", "oe_popup_request", "oe_open_path_request",
    "gc_context", "gc_guest", "gc_sandbox_scripts", "gc_allow_popups",
    "gc_window_open_action", "gc_preload_installed", "gc_partition", "gc_src_scheme",
    "gc_internal_endpoint",
    "dl_root_parts", "dl_target_parts", "dl_target_absolute", "dl_target_scheme",
    "dl_symlink_escape", "dl_guest_initiated", "dl_target",
    "td_scope", "td_session_exists", "td_supervisor_id", "td_cloud_session_id",
    "td_launcher_key", "td_launcher_key_in_use", "td_owned", "td_foreign",
    "td_last_holder_out", "td_ephemeral", "td_inside_root", "td_real_profile",
    "td_sandbox", "td_lightpanda", "td_pid", "td_stale_record", "td_profile_home",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "cdp_target": ("kind", "refusal", "selected_target_id", "target_type",
                   "private_url", "originless", "page_allowlisted"),
    "url_safety": ("kind", "refusal", "allowed", "scheme", "host", "floor_applied"),
    "cdp_call": ("kind", "refusal", "blocked_url", "allowed", "method"),
    "open_external": ("kind", "refusal", "allowed", "channel", "url"),
    "guest_containment": ("kind", "refusal", "contained", "required_window_open_action",
                          "allowed_schemes", "actions"),
    "download": ("kind", "refusal", "allowed", "destination", "within_root"),
    "teardown": ("kind", "refusal", "stop_browser", "parent_first", "bound_profile", "actions"),
}

CONTAINMENT_ACTIONS = (
    "deny_window_open", "no_allow_popups", "pin_preview_partition",
    "install_guest_preload", "web_schemes_only",
)


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _internal_target(url: str) -> bool:
    u = (url or "").strip().lower()
    return u.startswith(INTERNAL_TARGET_PREFIXES)


def _originless(url: str) -> bool:
    return (url or "").strip().lower().startswith(ORIGINLESS_PAGE_PREFIXES)


def _blocked_target(url: str, blocked: list[str]) -> bool:
    return url in blocked or _internal_target(url)


def _cdp_target(f: dict) -> dict:
    """``_current_page_private_url`` + target allowlist, fail-closed on unverified targets."""
    out = lambda refusal="", selected="", target_type="none", private_url="", originless=False, allow=False: {
        "kind": "cdp_target", "refusal": refusal, "selected_target_id": selected,
        "target_type": target_type, "private_url": private_url,
        "originless": originless, "page_allowlisted": allow,
    }
    if not f["endpoint"].strip().lower().startswith(("ws://", "wss://")):
        return out("invalid_endpoint")
    targets, tid = f["ct_targets"], f["ct_target_id"]
    acted = next((t for t in targets if t["target_id"] == tid), None) if tid else None
    page_urls = [t.get("url", "") or "" for t in targets if t.get("type") == "page"]
    originless = all(_originless(u) for u in page_urls)
    private_url = ""
    if not f["ct_verified"]:
        private_url = PAGE_URL_UNVERIFIED
    else:
        url = (acted or {}).get("url", "") or ""
        if url and _blocked_target(url, f["ct_blocked_urls"]):
            private_url = url
        elif url and acted.get("type") == "page":
            private_url = ""
        else:
            private_url = next((u for u in page_urls
                                if u and not _originless(u)
                                and _blocked_target(u, f["ct_blocked_urls"])), "")
    if private_url == PAGE_URL_UNVERIFIED:
        return out("targets_unverified", private_url=private_url, originless=originless)
    if private_url:
        return out("private_page", private_url=private_url, originless=originless)
    if acted is None:
        if tid:
            return out("unknown_target", originless=originless)
        return out(originless=originless)  # browser-level call: no page selected
    if acted.get("type") != "page":
        return out("not_a_page", target_type=acted.get("type", "none"), originless=originless)
    if _internal_target(acted.get("url", "") or ""):
        return out("internal_page", target_type="page", originless=originless)
    return out(selected=tid, target_type="page", originless=originless, allow=True)


def _url_safety(f: dict) -> dict:
    """``evaluate_url_safety`` / ``is_safe_url`` gates over injected DNS/config facts."""
    refusal = ""
    if f["us_secret"]:
        refusal = "secret_in_url"
    elif f["us_floor_reason"]:
        refusal = "ambiguous_authority"
    elif f["us_host"] in BLOCKED_HOSTNAMES:
        refusal = "metadata_endpoint"
    elif f["us_ips_always_blocked"]:
        refusal = "metadata_endpoint"
    elif f["us_scheme"] not in HTTP_SCHEMES:
        refusal = "unsupported_scheme"
    elif f["us_authority_reason"]:
        refusal = "ambiguous_authority"
    else:
        allow_private = f["us_allow_private"] or f["us_trusted_host"] or f["us_auto_local"]
        if not f["us_dns_ok"] and not f["us_is_ip_literal"]:
            refusal = "" if f["us_proxy"] else "dns_unverified"
        elif f["us_ips_private"] and not allow_private and not all(
                ip in f["us_ips_fake"] for ip in f["us_ips_private"]):
            refusal = "private_network"
        elif f["us_policy_error"]:
            refusal = "website_policy"
    return {
        "kind": "url_safety", "refusal": refusal, "allowed": not refusal,
        "scheme": f["us_scheme"], "host": f["us_host"], "floor_applied": True,
    }


def _cdp_call(f: dict) -> dict:
    """``_browser_cdp_private_guard``: param probes, metadata floor, page probe."""
    method = f["cc_method"].strip()

    def out(refusal="", blocked_url=""):
        return {"kind": "cdp_call", "refusal": refusal, "blocked_url": blocked_url,
                "allowed": not refusal, "method": method}

    if not method:
        return out("method_required")
    if not f["cc_endpoint_valid"]:
        return out("endpoint_invalid")
    skip = method.startswith(TEXT_INPUT_METHOD_PREFIX) or method in CDP_NON_FETCHING_METHODS
    urls = [] if skip else list(f["cc_urls"])
    blocked = set(f["cc_blocked_urls"])
    if f["cc_guard_active"]:
        for url in f["cc_probe_urls"]:
            if url in blocked:
                code = ("blocked_navigate" if method == "Page.navigate" else
                        "blocked_create_target" if method == "Target.createTarget" else
                        "blocked_expression")
                return out(code, url)
    for url in urls:
        if url in f["cc_metadata_urls"]:
            return out("metadata_endpoint", url)
    if not f["cc_guard_active"]:
        return out()
    if method not in METHOD_PARAM_GUARDS:
        for url in urls:
            if url.lower().startswith(("http://", "https://")) and url in blocked:
                return out("blocked_param", url)
    if method not in CDP_PRIVATE_PAGE_ALLOWED_METHODS:
        page = f["cc_private_page_url"]
        if page == PAGE_URL_UNVERIFIED:
            return out("targets_unverified")
        if page:
            return out("private_page", page)
    return out()


def _open_external(f: dict) -> dict:
    """GHSA-9f4c-93c8-jc8g guest trusted-click bridge, then http(s)-only admission."""
    refusal = ""
    if f["oe_popup_request"]:
        refusal = "popup_denied"
    elif f["oe_open_path_request"]:
        refusal = "open_path_denied"
    elif f["oe_partition"] != PREVIEW_GUEST_PARTITION:
        refusal = "wrong_partition"
    elif not f["oe_via_preload"]:
        refusal = "not_preload_bridge"
    elif not f["oe_trusted"]:
        refusal = "untrusted_click"
    elif f["oe_button"] != 0:
        refusal = "not_primary_button"
    elif not f["oe_anchor_target_blank"]:
        refusal = "not_anchor"
    elif not f["oe_url"]:
        refusal = "empty_url"
    elif f["oe_protocol"] not in PREVIEW_EXTERNAL_SCHEMES:
        refusal = "unsupported_scheme"
    return {
        "kind": "open_external", "refusal": refusal, "allowed": not refusal,
        "channel": OPEN_EXTERNAL_CHANNEL if not refusal else "", "url": f["oe_url"],
    }


def _guest_containment(f: dict) -> dict:
    """Artifact iframe + preview webview containment: no self-opened OS browser."""
    refusal = ""
    if f["gc_window_open_action"] != "deny":
        refusal = "window_open_not_denied"
    elif f["gc_allow_popups"]:
        refusal = "popups_enabled"
    elif f["gc_guest"] and f["gc_context"] == "preview_webview":
        if f["gc_partition"] != PREVIEW_GUEST_PARTITION:
            refusal = "wrong_partition"
        elif not f["gc_preload_installed"]:
            refusal = "untrusted_preload_missing"
    if not refusal and f["gc_internal_endpoint"]:
        refusal = "internal_src"
    elif not refusal and f["gc_src_scheme"] not in PREVIEW_EXTERNAL_SCHEMES:
        refusal = "non_web_src"
    return {
        "kind": "guest_containment", "refusal": refusal, "contained": not refusal,
        "required_window_open_action": "deny",
        "allowed_schemes": list(PREVIEW_EXTERNAL_SCHEMES),
        "actions": list(CONTAINMENT_ACTIONS),
    }


def _download(f: dict) -> dict:
    """Resolved (symlink-free) path must stay under the workspace/artifact root."""
    root, parts = tuple(f["dl_root_parts"]), tuple(f["dl_target_parts"])
    within = (bool(root) and f["dl_target_absolute"]
              and parts[: len(root)] == root and not f["dl_symlink_escape"])
    refusal = ""
    if f["dl_guest_initiated"]:
        refusal = "guest_download"
    elif not root:
        refusal = "no_root"
    elif not f["dl_target_absolute"]:
        refusal = "relative_path"
    elif f["dl_target_scheme"] not in ("", "http:", "https:"):
        refusal = "unsupported_scheme"
    elif f["dl_symlink_escape"]:
        refusal = "symlink_escape"
    elif not within:
        refusal = "outside_root"
    return {
        "kind": "download", "refusal": refusal, "allowed": not refusal,
        "destination": f["dl_target"], "within_root": within,
    }


def _teardown(f: dict) -> dict:
    """Supervisor before backend; parent-first stop; last-holder/identity fences."""
    actions: list[str] = []
    refusal = ""
    if f["td_ephemeral"] and not f["td_inside_root"]:
        refusal = "outside_root"
    if f["td_session_exists"]:
        if f["td_supervisor_id"]:
            actions.append("close_cdp_supervisor")
        if f["td_cloud_session_id"]:
            actions.append("close_cloud_session")
        if f["td_lightpanda"]:
            actions.append("stop_lightpanda")
        if f["td_launcher_key"] and not f["td_launcher_key_in_use"]:
            if f["td_sandbox"]:
                actions.append("stop_sandbox_browser")
            elif not f["td_real_profile"] and not refusal and not f["td_foreign"]:
                if f["td_stale_record"]:
                    refusal = "stale_identity"
                elif f["td_owned"] and f["td_last_holder_out"] and f["td_pid"] > 0:
                    actions.append("stop_browser_parent_first")
                    actions.append("clear_launch_record")
        actions.append("forget_session_tracking")
    else:
        actions.append("forget_session_tracking")
    if f["td_scope"] == "profile":
        actions.append("reset_profile_caches")
    stop = "stop_browser_parent_first" in actions
    return {
        "kind": "teardown", "refusal": refusal, "stop_browser": stop,
        "parent_first": stop or "stop_sandbox_browser" in actions or "stop_lightpanda" in actions,
        "bound_profile": bool(f["td_profile_home"]), "actions": actions,
    }


_RECOMPUTE = {
    "cdp_target": _cdp_target, "url_safety": _url_safety, "cdp_call": _cdp_call,
    "open_external": _open_external, "guest_containment": _guest_containment,
    "download": _download, "teardown": _teardown,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _target(target_id: str, kind: str = "page", url: str = "https://example.com/") -> dict:
    return {"target_id": target_id, "type": kind, "url": url}


def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        # CDP endpoint + target selection
        "endpoint": "ws://127.0.0.1:9222/devtools/browser/abc",
        "ct_targets": [_target("t-1")], "ct_target_id": "t-1", "ct_verified": True,
        "ct_blocked_urls": [],
        # URL safety / SSRF
        "us_url": "https://example.com/path", "us_scheme": "https",
        "us_host": "example.com", "us_authority_reason": "", "us_floor_reason": "",
        "us_ips_always_blocked": [], "us_ips_private": [], "us_ips_fake": [],
        "us_allow_private": False, "us_trusted_host": False, "us_dns_ok": True,
        "us_is_ip_literal": False, "us_proxy": False, "us_secret": False,
        "us_policy_error": "", "us_auto_local": False,
        # Raw CDP call guard
        "cc_method": "Target.getTargets", "cc_urls": [], "cc_probe_urls": [],
        "cc_metadata_urls": [], "cc_blocked_urls": [], "cc_guard_active": True,
        "cc_endpoint_valid": True, "cc_private_page_url": "",
        # Desktop openExternal
        "oe_protocol": "https:", "oe_url": "https://example.com/help",
        "oe_trusted": True, "oe_button": 0, "oe_anchor_target_blank": True,
        "oe_partition": PREVIEW_GUEST_PARTITION, "oe_via_preload": True,
        "oe_popup_request": False, "oe_open_path_request": False,
        # Guest containment
        "gc_context": "preview_webview", "gc_guest": True, "gc_sandbox_scripts": False,
        "gc_allow_popups": False, "gc_window_open_action": "deny",
        "gc_preload_installed": True, "gc_partition": PREVIEW_GUEST_PARTITION,
        "gc_src_scheme": "https:", "gc_internal_endpoint": False,
        # Download containment
        "dl_root_parts": ["home", "work", "artifacts"],
        "dl_target_parts": ["home", "work", "artifacts", "report.pdf"],
        "dl_target_absolute": True, "dl_target_scheme": "https:",
        "dl_symlink_escape": False, "dl_guest_initiated": False,
        "dl_target": "/home/work/artifacts/report.pdf",
        # Teardown
        "td_scope": "session", "td_session_exists": True, "td_supervisor_id": "sup-1",
        "td_cloud_session_id": "", "td_launcher_key": "browser-exec-default",
        "td_launcher_key_in_use": False, "td_owned": True, "td_foreign": False,
        "td_last_holder_out": True, "td_ephemeral": True, "td_inside_root": True,
        "td_real_profile": False, "td_sandbox": False, "td_lightpanda": False,
        "td_pid": 4242, "td_stale_record": False, "td_profile_home": "",
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert tuple(expected) == VERDICT_KEYS[kind], (kind, name, tuple(expected) ^ VERDICT_KEYS[kind])
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── cdp target selection (10) ────────────────────────────────────────────────
    add("cdp_target", "target_public_page_selected", _facts())
    add("cdp_target", "target_unverified_refuses", _facts(ct_verified=False))
    add("cdp_target", "target_selected_page_private_refuses", _facts(
        ct_target_id="t-2", ct_targets=[_target("t-1"), _target("t-2", url="http://10.0.0.5/")],
        ct_blocked_urls=["http://10.0.0.5/"]))
    add("cdp_target", "target_browser_level_scans_private_page", _facts(
        ct_target_id="", ct_targets=[_target("t-1", url="http://127.0.0.1:8080/")],
        ct_blocked_urls=["http://127.0.0.1:8080/"]))
    add("cdp_target", "target_originless_pages_not_scanned", _facts(
        ct_target_id="", ct_targets=[_target("t-1", url="about:blank"),
                                     _target("t-2", url="chrome://settings")]))
    add("cdp_target", "target_file_page_refuses", _facts(
        ct_targets=[_target("t-1", url="file:///etc/passwd")],
        ct_blocked_urls=["file:///etc/passwd"]))
    add("cdp_target", "target_internal_selected_refuses", _facts(
        ct_targets=[_target("t-1", url="chrome://extensions")]))
    add("cdp_target", "target_non_page_refuses", _facts(
        ct_targets=[_target("t-1", kind="service_worker")]))
    add("cdp_target", "target_unknown_id_refuses", _facts(ct_target_id="missing"))
    add("cdp_target", "target_non_ws_endpoint_refuses", _facts(endpoint="http://127.0.0.1:9222"))

    # ── URL safety / SSRF (13) ───────────────────────────────────────────────────
    add("url_safety", "url_public_https_allowed", _facts())
    add("url_safety", "url_secret_in_query_refuses", _facts(us_secret=True))
    add("url_safety", "url_ambiguous_authority_refuses", _facts(
        us_authority_reason="userinfo in authority"))
    add("url_safety", "url_floor_ambiguity_refuses", _facts(
        us_floor_reason="backslash in authority"))
    add("url_safety", "url_metadata_hostname_refuses", _facts(
        us_host="metadata.google.internal"))
    add("url_safety", "url_metadata_ip_refuses", _facts(
        us_host="169.254.169.254", us_ips_always_blocked=["169.254.169.254"]))
    add("url_safety", "url_non_http_scheme_refuses", _facts(
        us_url="file:///etc/passwd", us_scheme="file", us_host=""))
    add("url_safety", "url_private_ip_refuses", _facts(
        us_host="internal.example", us_ips_private=["10.1.2.3"]))
    add("url_safety", "url_allow_private_opt_in_allows", _facts(
        us_host="internal.example", us_ips_private=["10.1.2.3"], us_allow_private=True))
    add("url_safety", "url_trusted_private_host_allows", _facts(
        us_host="multimedia.nt.qq.com.cn", us_ips_private=["198.18.0.1"],
        us_trusted_host=True))
    add("url_safety", "url_dns_failure_fails_closed", _facts(us_dns_ok=False))
    add("url_safety", "url_dns_failure_proxy_delegates", _facts(us_dns_ok=False, us_proxy=True))
    add("url_safety", "url_website_policy_refuses", _facts(us_policy_error="Blocked: site policy"))
    add("url_safety", "url_auto_local_relaxes_private_only", _facts(
        us_host="localhost", us_ips_private=["127.0.0.1"], us_auto_local=True))
    add("url_safety", "url_metadata_floor_beats_auto_local", _facts(
        us_host="169.254.169.254", us_ips_always_blocked=["169.254.169.254"],
        us_auto_local=True, us_allow_private=True))

    # ── raw CDP call guard (12) ──────────────────────────────────────────────────
    add("cdp_call", "call_target_list_allowed", _facts())
    add("cdp_call", "call_navigate_blocked_target", _facts(
        cc_method="Page.navigate", cc_probe_urls=["http://10.0.0.5/"],
        cc_urls=["http://10.0.0.5/"], cc_blocked_urls=["http://10.0.0.5/"]))
    add("cdp_call", "call_create_blank_allowed", _facts(
        cc_method="Target.createTarget", cc_probe_urls=["about:blank"]))
    add("cdp_call", "call_create_private_blocked", _facts(
        cc_method="Target.createTarget", cc_probe_urls=["http://127.0.0.1/"],
        cc_urls=["http://127.0.0.1/"], cc_blocked_urls=["http://127.0.0.1/"]))
    add("cdp_call", "call_expression_blocked_literal", _facts(
        cc_method="Runtime.evaluate", cc_probe_urls=["http://192.168.1.1/"],
        cc_blocked_urls=["http://192.168.1.1/"]))
    add("cdp_call", "call_metadata_floor_even_when_guard_off", _facts(
        cc_method="Network.loadNetworkResource", cc_guard_active=False,
        cc_urls=["http://169.254.169.254/latest/meta-data/"],
        cc_metadata_urls=["http://169.254.169.254/latest/meta-data/"]))
    add("cdp_call", "call_unlisted_method_param_refuses", _facts(
        cc_method="Network.loadNetworkResource", cc_urls=["http://10.1.2.3/file"],
        cc_blocked_urls=["http://10.1.2.3/file"]))
    add("cdp_call", "call_input_text_ignores_urls", _facts(
        cc_method="Input.insertText", cc_urls=["http://10.1.2.3/file"],
        cc_blocked_urls=["http://10.1.2.3/file"]))
    add("cdp_call", "call_non_fetching_method_ignores_urls", _facts(
        cc_method="Network.setBlockedURLs", cc_urls=["http://169.254.169.254/"],
        cc_metadata_urls=["http://169.254.169.254/"]))
    add("cdp_call", "call_unverified_page_refuses", _facts(
        cc_method="Runtime.evaluate", cc_private_page_url=PAGE_URL_UNVERIFIED))
    add("cdp_call", "call_private_page_refuses", _facts(
        cc_method="Runtime.evaluate", cc_private_page_url="http://127.0.0.1:8000/"))
    add("cdp_call", "call_page_allowlisted_method_skips_page_probe", _facts(
        cc_method="Page.reload", cc_private_page_url="http://127.0.0.1:8000/"))
    add("cdp_call", "call_missing_method_refuses", _facts(cc_method=""))
    add("cdp_call", "call_non_ws_endpoint_refuses", _facts(
        cc_method="Target.getTargets", cc_endpoint_valid=False))

    # ── openExternal trusted click (11) ──────────────────────────────────────────
    add("open_external", "external_trusted_anchor_allowed", _facts())
    add("open_external", "external_popup_denied", _facts(oe_popup_request=True))
    add("open_external", "external_synthetic_click_denied", _facts(oe_trusted=False))
    add("open_external", "external_secondary_button_denied", _facts(oe_button=2))
    add("open_external", "external_non_anchor_denied", _facts(oe_anchor_target_blank=False))
    add("open_external", "external_wrong_partition_denied", _facts(
        oe_partition="persist:other"))
    add("open_external", "external_direct_ipc_denied", _facts(oe_via_preload=False))
    add("open_external", "external_file_scheme_denied", _facts(
        oe_protocol="file:", oe_url="file:///etc/passwd"))
    add("open_external", "external_mailto_scheme_denied", _facts(
        oe_protocol="mailto:", oe_url="mailto:a@example.com"))
    add("open_external", "external_empty_url_denied", _facts(oe_url=""))
    add("open_external", "external_open_path_request_denied", _facts(
        oe_open_path_request=True, oe_protocol="file:"))

    # ── guest containment (8) ────────────────────────────────────────────────────
    add("guest_containment", "guest_webview_contained", _facts())
    add("guest_containment", "guest_popups_enabled_refuses", _facts(gc_allow_popups=True))
    add("guest_containment", "guest_window_open_allow_refuses", _facts(
        gc_window_open_action="allow"))
    add("guest_containment", "guest_wrong_partition_refuses", _facts(
        gc_partition="persist:other"))
    add("guest_containment", "guest_preload_missing_refuses", _facts(
        gc_preload_installed=False))
    add("guest_containment", "guest_artifact_iframe_contained", _facts(
        gc_context="artifact_iframe", gc_sandbox_scripts=True))
    add("guest_containment", "guest_internal_src_refuses", _facts(
        gc_internal_endpoint=True, gc_src_scheme="chrome:"))
    add("guest_containment", "guest_data_src_refuses", _facts(gc_src_scheme="data:"))

    # ── download containment (7) ─────────────────────────────────────────────────
    add("download", "download_inside_root_allowed", _facts())
    add("download", "download_traversal_refuses", _facts(
        dl_target_parts=["home", "work", "etc", "passwd"],
        dl_target="/home/work/etc/passwd"))
    add("download", "download_relative_refuses", _facts(
        dl_target_absolute=False, dl_target="artifacts/report.pdf"))
    add("download", "download_guest_initiated_refuses", _facts(dl_guest_initiated=True))
    add("download", "download_symlink_escape_refuses", _facts(dl_symlink_escape=True))
    add("download", "download_no_root_refuses", _facts(dl_root_parts=[]))
    add("download", "download_file_scheme_refuses", _facts(dl_target_scheme="file:"))

    # ── teardown (10) ────────────────────────────────────────────────────────────
    add("teardown", "teardown_owned_ephemeral_stops_parent_first", _facts())
    add("teardown", "teardown_no_session_forgets_tracking", _facts(
        td_session_exists=False, td_supervisor_id=""))
    add("teardown", "teardown_foreign_browser_never_stopped", _facts(td_foreign=True))
    add("teardown", "teardown_shared_browser_kept_for_other_holder", _facts(
        td_launcher_key_in_use=True))
    add("teardown", "teardown_stale_identity_never_signals", _facts(td_stale_record=True))
    add("teardown", "teardown_real_profile_outlives_session", _facts(td_real_profile=True))
    add("teardown", "teardown_cloud_session_closes", _facts(
        td_cloud_session_id="bb-123", td_launcher_key=""))
    add("teardown", "teardown_sandbox_browser_stops", _facts(td_sandbox=True))
    add("teardown", "teardown_lightpanda_stops", _facts(td_lightpanda=True))
    add("teardown", "teardown_profile_scope_resets_caches", _facts(
        td_scope="profile", td_profile_home="home-a"))
    add("teardown", "teardown_outside_root_never_reaped", _facts(td_inside_root=False))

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
            "All facts injected (no DNS/socket/browser/fs/clock/env/config). Constants + field "
            "lists read with ast from the pinned Python sources; desktop gates text-asserted."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "cdp_private_page_allowed_methods": list(CDP_PRIVATE_PAGE_ALLOWED_METHODS),
        "originless_page_prefixes": list(ORIGINLESS_PAGE_PREFIXES),
        "internal_target_prefixes": list(INTERNAL_TARGET_PREFIXES),
        "page_url_unverified": PAGE_URL_UNVERIFIED,
        "method_param_guards": list(METHOD_PARAM_GUARDS),
        "cdp_non_fetching_methods": list(CDP_NON_FETCHING_METHODS),
        "text_input_method_prefix": TEXT_INPUT_METHOD_PREFIX,
        "cdp_docs_url": CDP_DOCS_URL,
        "cdp_timeout_min_s": CDP_TIMEOUT_MIN_S,
        "cdp_timeout_max_s": CDP_TIMEOUT_MAX_S,
        "http_schemes": list(HTTP_SCHEMES),
        "blocked_hostnames": list(BLOCKED_HOSTNAMES),
        "metadata_v4": list(METADATA_V4),
        "always_blocked_networks": list(ALWAYS_BLOCKED_NETWORKS),
        "blocked_ipv6_special_use_networks": list(BLOCKED_IPV6_SPECIAL_USE_NETWORKS),
        "cgnat_network": CGNAT_NETWORK,
        "trusted_private_ip_hosts": list(TRUSTED_PRIVATE_IP_HOSTS),
        "max_ssrf_connect_ips": MAX_SSRF_CONNECT_IPS,
        "private_host_suffixes": list(PRIVATE_HOST_SUFFIXES),
        "preview_guest_partition": PREVIEW_GUEST_PARTITION,
        "preview_external_channel": PREVIEW_EXTERNAL_CHANNEL,
        "preview_external_schemes": list(PREVIEW_EXTERNAL_SCHEMES),
        "open_external_channel": OPEN_EXTERNAL_CHANNEL,
        "advisory": ADVISORY,
        "containment_actions": list(CONTAINMENT_ACTIONS),
        "devtools_file": DEVTOOLS_FILE,
        "sandbox_bypass_args": list(SANDBOX_BYPASS_ARGS),
        "ephemeral_root_parts": list(EPHEMERAL_ROOT_PARTS),
        "private_dir_mode_bits": list(PRIVATE_DIR_MODE_BITS),
        "default_timeout_s": DEFAULT_TIMEOUT_S,
        "min_timeout_s": MIN_TIMEOUT_S,
        "max_timeout_s": MAX_TIMEOUT_S,
        "session_name_re": SESSION_NAME_RE,
        "url_literal_re": URL_LITERAL_RE,
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    import json
    _OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
