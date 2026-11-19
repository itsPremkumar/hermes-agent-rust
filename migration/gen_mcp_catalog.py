"""Record the MCP client contract from the pinned Python (F4-MCP).

Writes migration/fixtures/mcp_catalog.json. Rust `hermes_contracts::mcp_catalog`
mirrors the tables and replays the recorded facts in
`rust/hermes_contracts/tests/mcp_catalog_parity.rs`; the Python freshness guard
is `migration/test_mcp_catalog_parity.py`.

Recorded surfaces (no network, no credentials, no server connections):
  - protocol: the JSON-RPC method names the pinned ``mcp`` SDK emits for every
    request/notification the client constructs, the literal content-type
    preflight body, protocol versions and the -32601 sentinel;
  - transports: the stdio / streamable HTTP / SSE kinds and the ``url in
    config`` routing rule;
  - config: the per-server config keys read by the ``tools.mcp_tool_*`` family
    (source scan) plus ``mcp_server_enabled`` / trust normalization decision
    tables and the include/exclude filter semantics;
  - tools: the ``mcp__<server>__<tool>`` registry naming (the 64-char clamp is
    SHA-256-backed and stays Python-only) and the frozen utility-tool schemas;
  - scope: `_mcp_registry_scope` / `_server_visible_in_scope` /
    `tools.mcp_tool_scope` key semantics with the registry facts INJECTED
    (patched collaborators inside the hermetic subprocess).

Deliberately NOT mirrored (SDK-dependent runtime behavior stays Python-only):
real server connections, OAuth flows, keepalive/reconnect state machines, the
schema cache, and the SHA-256 hash-suffix tool-name clamp.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "mcp_catalog.json"

_CREDENTIAL_ENV_MARKERS = ("KEY", "TOKEN", "SECRET", "PASSWORD")

# ---- hermetic collection (fresh temp HERMES_HOME, stripped env) ------------

_COLLECT_CODE = (
    "import inspect, json, sys\n"
    f"sys.path.insert(0, {str(_REPO)!r})\n"
    "import mcp.types as mcp_types\n"
    "import mcp.client.session as mcp_session\n"
    "import toolsets\n"
    "from tools import mcp_tool as core\n"
    "from tools import mcp_tool_scope, mcp_tool_schema\n"
    "from tools.mcp_tool_common import mcp_server_enabled\n"
    "from tools.mcp_tool_costs import CONFIG_KEYS as COST_CONFIG_KEYS\n"
    "from tools.mcp_tool_registration import _normalize_server_trust\n"
    "from tools.mcp_tool_transport import _PROBE_INITIALIZE_BODY\n"
    "from tools.registry import ToolRegistry\n"
    "import tools.registry as registry_mod\n"
    "import agent.secret_scope as secret_mod\n"
    "# Bind the SDK-era handshake version the connect path actually seeds the\n"
    "# MCP-Protocol-Version header with (the module default is the pre-probe\n"
    "# fallback until _ensure_mcp_sdk() runs).\n"
    "core._ensure_mcp_sdk()\n"
    "\n"
    "def method_of(cls):\n"
    "    field = getattr(cls, 'model_fields', {}).get('method')\n"
    "    return field.default if field is not None else None\n"
    "\n"
    "REQUEST_TYPES = {\n"
    "    'initialize': 'InitializeRequest', 'server/discover': 'DiscoverRequest',\n"
    "    'ping': 'PingRequest', 'tools/list': 'ListToolsRequest',\n"
    "    'tools/call': 'CallToolRequest', 'resources/list': 'ListResourcesRequest',\n"
    "    'resources/read': 'ReadResourceRequest', 'resources/subscribe': 'SubscribeRequest',\n"
    "    'resources/unsubscribe': 'UnsubscribeRequest', 'prompts/list': 'ListPromptsRequest',\n"
    "    'prompts/get': 'GetPromptRequest',\n"
    "}\n"
    "methods = [{'method': name, 'kind': 'request', 'sdk_type': sdk,\n"
    "            'emitted_by_sdk': method_of(getattr(mcp_types, sdk, None)) == name}\n"
    "           for name, sdk in REQUEST_TYPES.items()]\n"
    "methods.append({'method': 'notifications/initialized', 'kind': 'notification',\n"
    "                'sdk_type': 'InitializedNotification',\n"
    "                'emitted_by_sdk': True})\n"
    "notifications = sorted(\n"
    "    method_of(arg) for arg in mcp_types.ServerNotification.__args__\n"
    "    if method_of(arg) is not None)\n"
    "session_methods = [m for m in ('initialize', 'discover', 'list_tools', 'call_tool',\n"
    "                               'list_resources', 'read_resource', 'list_prompts',\n"
    "                               'get_prompt', 'send_ping', 'send_notification',\n"
    "                               'send_request', 'adopt')\n"
    "                    if hasattr(mcp_session.ClientSession, m)]\n"
    "def key_json(key):\n"
    "    return [key[0], key[1]] if isinstance(key, tuple) else key\n"
    "\n"
    "def record_registry_scope(session_scope, serves_routed, current_scope):\n"
    "    orig_css = registry_mod.current_session_tool_scope\n"
    "    orig_srp = secret_mod.serves_routed_profile\n"
    "    orig_csk = ToolRegistry.current_scope_key\n"
    "    registry_mod.current_session_tool_scope = lambda: session_scope\n"
    "    secret_mod.serves_routed_profile = lambda: serves_routed\n"
    "    ToolRegistry.current_scope_key = staticmethod(lambda: current_scope)\n"
    "    try:\n"
    "        return core._mcp_registry_scope()\n"
    "    finally:\n"
    "        registry_mod.current_session_tool_scope = orig_css\n"
    "        secret_mod.serves_routed_profile = orig_srp\n"
    "        ToolRegistry.current_scope_key = orig_csk\n"
    "\n"
    "def record_visible(key, owner, adopted, scope):\n"
    "    core._server_scope_keys = {key: owner}\n"
    "    core._server_tool_scopes = {key: set(adopted)}\n"
    "    try:\n"
    "        return core._server_visible_in_scope(key, scope)\n"
    "    finally:\n"
    "        core._server_scope_keys = {}\n"
    "        core._server_tool_scopes = {}\n"
    "\n"
    "def record_key_visible(key, adopted, scope):\n"
    "    core._server_tool_scopes = {key: set(adopted)}\n"
    "    try:\n"
    "        return mcp_tool_scope._key_visible_in_scope(key, scope)\n"
    "    finally:\n"
    "        core._server_tool_scopes = {}\n"
    "\n"
    "def record_resolve(name, scope, servers, lazy, tool_scopes):\n"
    "    core._servers = servers\n"
    "    core._lazy_server_configs = lazy\n"
    "    core._server_tool_scopes = tool_scopes\n"
    "    try:\n"
    "        return mcp_tool_scope._resolve_server_key(name, scope, current=False)\n"
    "    finally:\n"
    "        core._servers = {}\n"
    "        core._lazy_server_configs = {}\n"
    "        core._server_tool_scopes = {}\n"
    "\n"
    "scoped_key = ('profile-a', 'shared-server')\n"
    "payload = {\n"
    "    'protocol': {\n"
    "        'latest_protocol_version': str(mcp_types.LATEST_PROTOCOL_VERSION),\n"
    "        'handshake_version': str(core.LATEST_HANDSHAKE_VERSION),\n"
    "        'fallback_protocol_version': core.LATEST_PROTOCOL_VERSION,\n"
    "        'jsonrpc_method_not_found': core._JSONRPC_METHOD_NOT_FOUND,\n"
    "        'probe_initialize_body': _PROBE_INITIALIZE_BODY,\n"
    "        'methods': methods,\n"
    "        'server_notification_methods': notifications,\n"
    "        'session_methods': sorted(session_methods),\n"
    "    },\n"
    "    'transports': {\n"
    "        'kinds': ['stdio', 'streamable_http', 'sse'],\n"
    "        'content_types': list(core.MCPServerTask._MCP_CONTENT_TYPES),\n"
    "        'is_http_cases': [\n"
    "            {'config': cfg, 'expected': ('url' in cfg)}\n"
    "            for cfg in ({'command': 'npx x'}, {'url': 'https://x.example/mcp'},\n"
    "                        {'url': 'https://x.example/mcp', 'command': 'npx x'}, {})\n"
    "        ],\n"
    "    },\n"
    "    'config': {\n"
    "        'cost_keys': list(COST_CONFIG_KEYS),\n"
    "        'tools_filter_keys': ['include', 'exclude', 'resources', 'prompts'],\n"
    "        'enabled_cases': [\n"
    "            {'config': cfg, 'expected': mcp_server_enabled(cfg)}\n"
    "            for cfg in ({'enabled': True}, {'enabled': False}, {}, {'enabled': 'false'},\n"
    "                        {'enabled': '0'}, {'enabled': 'yes'}, {'enabled': None},\n"
    "                        {'disabled': True}, {'enabled': True, 'disabled': True},\n"
    "                        {'disabled': False}, {'enabled': 'garbage'})\n"
    "        ],\n"
    "        'trust_cases': [\n"
    "            {'value': value, 'expected': _normalize_server_trust(value)}\n"
    "            for value in (None, 'full', 'FULL', 'untrusted', 'trusted', '')\n"
    "        ],\n"
    "    },\n"
    "    'tools': {\n"
    "        'tool_name_prefix': mcp_tool_schema.MCP_TOOL_NAME_PREFIX,\n"
    "        'name_cases': [\n"
    "            {'server': server, 'tool': tool,\n"
    "             'expected': mcp_tool_schema.mcp_prefixed_tool_name(server, tool)}\n"
    "            for server, tool in (('demo', 'read_file'), ('my server', 'get-weather'),\n"
    "                                 ('svc.x', 't'), ('', 't'), ('UPPER_CASE', 'Tool-9'),\n"
    "                                 ('demo', ''), ('acp-session:abc', 'list_files'))\n"
    "        ],\n"
    "        'name_clamping_python_only': [\n"
    "            {'server': 'a' * 30, 'tool': 'b' * 30,\n"
    "             'expected': mcp_tool_schema.mcp_prefixed_tool_name('a' * 30, 'b' * 30)},\n"
    "        ],\n"
    "        'utility_handler_keys': [spec[0] for spec in mcp_tool_schema._UTILITY_TOOL_SPECS],\n"
    "        'utility_schemas': mcp_tool_schema._build_utility_schemas('demo'),\n"
    "        'filter_cases': [\n"
    "            {'tool_name': tool_name, 'patterns': sorted(patterns),\n"
    "             'expected': mcp_tool_schema.matches_name_filter(tool_name, set(patterns))}\n"
    "            for tool_name, patterns in (\n"
    "                ('web_search', ['web_search']), ('web_search', ['web_*']),\n"
    "                ('web_search', ['search_*']), ('web_search', []),\n"
    "                ('web_search', ['WEB_*']), ('web_search', ['web_*', 'x']),\n"
    "                ('read-file', ['read?file']), ('a.b', ['a.b']),\n"
    "                ('tool_v2', ['tool_*']), ('tool_v2', ['*v1']),\n"
    "                ('web_search', ['*']))\n"
    "        ],\n"
    "    },\n"
    "    'scope': {\n"
    "        'registry_scope_cases': [\n"
    "            {'session_scope': s, 'serves_routed_profile': r, 'current_scope': c,\n"
    "             'expected': record_registry_scope(s, r, c)}\n"
    "            for s, r, c in ((None, False, 'profile-a'), ('session-1', False, 'profile-a'),\n"
    "                            (None, True, 'profile-a'), (None, True, None),\n"
    "                            ('session-1', True, 'profile-a'))\n"
    "        ],\n"
    "        'server_key_cases': [\n"
    "            {'name': name, 'scope': scope, 'expected': key_json(mcp_tool_scope._server_key(name, scope, current=False))}\n"
    "            for name, scope in (('github', None), ('github', 'profile-a'))\n"
    "        ],\n"
    "        'key_accessor_cases': [\n"
    "            {'key': key_json(k), 'name': mcp_tool_scope._key_name(k),\n"
    "             'scope': mcp_tool_scope._key_scope(k)}\n"
    "            for k in ('github', ('profile-a', 'github'))\n"
    "        ],\n"
    "        'server_visible_cases': [\n"
    "            {'key': key_json(key), 'owner': owner, 'adopted': adopted, 'scope': scope,\n"
    "             'expected': record_visible(key, owner, adopted, scope)}\n"
    "            for key, owner, adopted, scope in (\n"
    "                (scoped_key, 'profile-a', ['profile-b'], 'profile-a'),\n"
    "                (scoped_key, 'profile-a', ['profile-b'], 'profile-b'),\n"
    "                (scoped_key, 'profile-a', ['profile-b'], 'profile-c'),\n"
    "                (scoped_key, 'profile-a', [], 'profile-a'),\n"
    "                (scoped_key, 'profile-a', [], 'profile-b'),\n"
    "                (scoped_key, 'profile-a', ['profile-b'], None),\n"
    "                ('bare-server', None, ['profile-a'], 'profile-a'),\n"
    "                ('bare-server', None, [], 'profile-a'))\n"
    "        ],\n"
    "        'key_visible_cases': [\n"
    "            {'key': key_json(key), 'adopted': adopted, 'scope': scope,\n"
    "             'expected': record_key_visible(key, adopted, scope)}\n"
    "            for key, adopted, scope in (\n"
    "                (scoped_key, ['profile-b'], 'profile-a'),\n"
    "                (scoped_key, ['profile-b'], 'profile-b'),\n"
    "                (scoped_key, ['profile-b'], 'profile-c'),\n"
    "                (scoped_key, ['profile-b'], None),\n"
    "                ('bare-server', ['profile-a'], 'profile-a'))\n"
    "        ],\n"
    "        'resolve_server_key_cases': [\n"
    "            {'name': name, 'scope': scope,\n"
    "             'servers': [key_json(k) for k in servers],\n"
    "             'lazy': [key_json(k) for k in lazy],\n"
    "             'tool_scopes': [{'key': key_json(k), 'scopes': sorted(v)} for k, v in tool_scopes.items()],\n"
    "             'expected': key_json(record_resolve(name, scope,\n"
    "                                                 {k: {} for k in servers},\n"
    "                                                 {k: {} for k in lazy},\n"
    "                                                 dict(tool_scopes)))}\n"
    "            for name, scope, servers, lazy, tool_scopes in (\n"
    "                ('github', None, ['github'], [], {}),\n"
    "                ('github', 'profile-a', [], [], {}),\n"
    "                ('github', 'profile-a', [('profile-a', 'github')], [], {}),\n"
    "                ('github', 'profile-a', [], [('profile-a', 'github')], {}),\n"
    "                ('shared', 'profile-b', [('profile-a', 'shared')], [],\n"
    "                 {('profile-a', 'shared'): ['profile-b']}),\n"
    "                ('shared', 'profile-c', [('profile-a', 'shared')], [],\n"
    "                 {('profile-a', 'shared'): ['profile-b']}),\n"
    "                ('shared', 'profile-b', [], [],\n"
    "                 {('profile-a', 'shared'): ['profile-b']}))\n"
    "        ],\n"
    "    },\n"
    "    'toolset_surface': {\n"
    "        'static_mcp_toolsets': sorted(\n"
    "            n for n in toolsets.TOOLSETS if n.startswith('mcp')),\n"
    "    },\n"
    "}\n"
    "json.dump(payload, open(sys.argv[1], 'w', encoding='utf-8'), ensure_ascii=False)"
)


def _collect() -> dict:
    """Run the collection in a fresh subprocess: temp HERMES_HOME, no credential
    env, ``-I``. Output goes through a temp file because importing hermes
    modules prints banners to stdout."""
    env = {k: v for k, v in os.environ.items()
           if not any(marker in k.upper() for marker in _CREDENTIAL_ENV_MARKERS)}
    with tempfile.TemporaryDirectory() as home:
        env["HERMES_HOME"] = home
        env["PYTHONPATH"] = str(_REPO)
        out_path = Path(home) / "mcp_catalog.json"
        proc = subprocess.run(
            [sys.executable, "-I", "-c", _COLLECT_CODE, str(out_path)], env=env,
            capture_output=True, text=True, encoding="utf-8")
        if proc.returncode != 0:
            raise RuntimeError("hermetic MCP collection failed:\n" + proc.stderr[-2000:])
        return json.loads(out_path.read_text(encoding="utf-8"))


# ---- source scans over the pinned repo (read-only, no imports) -------------

# Per-server config keys: every literal read from a server config dict across
# the ``tools.mcp_tool_*`` family (receivers: ``config``, ``cfg``,
# ``self._config``, optionally wrapped in ``(x or {})``). The scan is the
# freshness guard: a new key appears here (and fails the Rust parity test) as
# soon as the Python reads it.
_CONFIG_KEY_RE = re.compile(
    r"(?:\bconfig\b|\bcfg\b|self\._config)\s*(?:or\s*\{\})?\)?\s*\.\s*get\(\s*[\"']([a-z_]+)[\"']")
_TOOLS_FILTER_RE = re.compile(r"tools_filter\.get\(\s*[\"']([a-z_]+)[\"']")
_EVENTS_RPC_RE = re.compile(r"_send\(\s*session,\s*\"([a-z/]+)\"")
_TOOLSET_TEMPLATE_RE = re.compile(r"toolset_name = f\"mcp-\{name\}\"|register_toolset_alias\(name, f\"mcp-\{name\}\"\)")


def _scan_config_keys() -> list[str]:
    keys: set[str] = set()
    tools_dir = _REPO / "tools"
    for path in sorted(tools_dir.glob("mcp_tool*.py")):
        text = path.read_text(encoding="utf-8")
        keys.update(_CONFIG_KEY_RE.findall(text))
        keys.update(_TOOLS_FILTER_RE.findall(text))
    return sorted(keys)


def _scan_events_methods() -> list[str]:
    text = (_REPO / "tools" / "mcp_tool_events.py").read_text(encoding="utf-8")
    return sorted(set(_EVENTS_RPC_RE.findall(text)))


# `mcp_servers.<name>.protocol` mode values accepted by _negotiate_session:
# the `mode in (...)` literals in tools/mcp_tool_transport.py plus the "auto"
# default (the branch guard reads `mode != "auto"`).
_PROTOCOL_MODE_RE = re.compile(r"mode in \((.*?)\)", re.S)
_PROTOCOL_MODE_VALUE_RE = re.compile(r"[\"']([a-z0-9\-]+)[\"']")


def _scan_protocol_modes() -> list[str]:
    text = (_REPO / "tools" / "mcp_tool_transport.py").read_text(encoding="utf-8")
    modes = {"auto"}
    for chunk in _PROTOCOL_MODE_RE.findall(text):
        modes.update(_PROTOCOL_MODE_VALUE_RE.findall(chunk))
    return sorted(modes)


def _toolset_template_present() -> bool:
    text = (_REPO / "tools" / "mcp_tool_registration.py").read_text(encoding="utf-8")
    return bool(_TOOLSET_TEMPLATE_RE.search(text))


def main() -> None:
    collected = _collect()
    collected["config"]["server_keys"] = _scan_config_keys()
    collected["config"]["protocol_mode_values"] = _scan_protocol_modes()
    collected["protocol"]["events_rpc_methods"] = _scan_events_methods()
    collected["toolset_surface"]["toolset_alias_template"] = "mcp-{name}"
    collected["toolset_surface"]["alias_registration_in_source"] = _toolset_template_present()

    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(json.dumps(collected, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {FIXTURE} ({FIXTURE.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
