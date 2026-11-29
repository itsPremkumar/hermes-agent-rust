"""Record deterministic SSH REMOTE-BACKEND decisions from pinned sources.

Source of truth (read with :mod:`ast` / literal source assertions, never imported):
  * ``hermes_cli/gateway_connections_ssh_transport.py`` — host/user/port/key
    validation, the base OpenSSH options, exec/master/control arg builders,
    loopback-only forward spec and the ordered stderr classifier.
  * ``hermes_cli/gateway_connections_ssh_remote.py`` — profile arg normalization,
    remote home validation/install root, token fingerprint + lockfile reuse
    contract, spawn-command flags, bounded probe/forward/connect loops.
  * ``hermes_cli/gateway_connections_ssh.py`` — the connection fingerprint tuple,
    ownership id and the live-reuse / teardown / redial gate.
  * ``hermes_cli/gateway_runtime_attach.py`` — discover-only budget and the
    elevated Windows session rule (attach, never start).
  * ``apps/desktop/electron/ssh-connection.ts``, ``ssh-config.ts``,
    ``connection-config.ts`` — key/agent auth, no-password host field and the
    token/oauth auth-mode resolution ladder.
  * ``website/docs/developer-guide/gateway-ssh-clients.md`` — the six client
    rules (probe first, service-session attach-only, attach --start on every
    dial, forward loopback, one served channel, one path per connection).
  * ``gateway/AGENTS.md``, ``tui_gateway/AGENTS.md`` — profile scope and the
    URL + single-use ticket attach contract.

The native decision core is ``rust/hermes_backend/src/gateway_ssh.rs``; its byte
replay is ``rust/hermes_backend/tests/gateway_ssh_parity.rs``; the freshness
guard is ``migration/test_gateway_ssh_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_ssh_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]

TRANSPORT = _REPO / "hermes_cli" / "gateway_connections_ssh_transport.py"
REMOTE = _REPO / "hermes_cli" / "gateway_connections_ssh_remote.py"
FACADE = _REPO / "hermes_cli" / "gateway_connections_ssh.py"
ATTACH = _REPO / "hermes_cli" / "gateway_runtime_attach.py"
PROGRAMS = _REPO / "hermes_cli" / "gateway_connections_ssh_programs.py"
TS_SSH_CONNECTION = _REPO / "apps" / "desktop" / "electron" / "ssh-connection.ts"
TS_SSH_CONFIG = _REPO / "apps" / "desktop" / "electron" / "ssh-config.ts"
TS_CONNECTION_CONFIG = _REPO / "apps" / "desktop" / "electron" / "connection-config.ts"
TS_OAUTH_PARTITION = _REPO / "apps" / "desktop" / "electron" / "oauth-partition.ts"
DOC_CLIENTS = _REPO / "website" / "docs" / "developer-guide" / "gateway-ssh-clients.md"
GATEWAY_AGENTS = _REPO / "gateway" / "AGENTS.md"
TUI_AGENTS = _REPO / "tui_gateway" / "AGENTS.md"
ROOT_AGENTS = _REPO / "AGENTS.md"
RUST_CORE = _REPO / "rust" / "hermes_backend" / "src" / "gateway_ssh.rs"
OUT = _REPO / "migration" / "fixtures" / "gateway_ssh.json"

# Constants mirrored in the Rust core; the assertions below make drift a
# regeneration failure rather than a silent fixture change.
DEFAULT_SSH_PORT = 22
DEFAULT_CONNECT_TIMEOUT_S = 15.0
DEFAULT_EXEC_TIMEOUT_S = 20.0
DEFAULT_FORWARD_TIMEOUT_S = 15.0
REMOTE_PROBE_TIMEOUT_S = 15
CONTROL_PERSIST_S = 300
SUN_PATH_MAX = 104
HEALTH_TIMEOUT_S = 30.0
DISCOVER_TIMEOUT = 5.0
PROTOCOL_VERSION = 1
LOCKFILE_SCHEMA_VERSION = 2
DEFAULT_READY_TIMEOUT_S = 120.0
SUPPORTED_REMOTE_OS = ("Linux", "Darwin")
PROBE_VERDICT_ATTEMPTS = 3
CONNECT_ATTEMPTS = 3
FORWARD_BIND_ATTEMPTS = 3
REMOTE_NOFILE_SOFT_LIMIT = 65_536

AUTH_MODES = ("oauth", "token")
FINGERPRINT_HEX_LEN = 32
CONTROL_DIGEST_HEX_LEN = 16
PROFILE_ID_RE = r"^[a-z0-9][a-z0-9_-]{0,63}$"
SAFE_HOME_RE = r"^(/|~/)[A-Za-z0-9._/+-]+$"
NONCE_RE = r"[0-9a-f]{16}"
OWNERSHIP_RE = r"[0-9a-f]{32}"

FAILURE_KINDS = (
    "host-key-changed", "interactive-auth", "auth-failed", "unreachable",
    "timeout", "unknown", "transient-transport-error", "remote-lockfile-skew",
    "update-in-progress", "update-required", "unsupported-platform",
    "hermes-not-found", "spawn-failed", "ready-timeout", "remote-ownership-contended",
)
REMEDIES = {
    "host-key-changed": "verify-host-key",
    "interactive-auth": "interactive-check",
    "auth-failed": "load-key-in-agent",
    "unreachable": "check-network",
    "timeout": "retry",
    "unknown": "none",
    "transient-transport-error": "retry",
    "remote-lockfile-skew": "delete-foreign-record",
    "update-in-progress": "wait-for-update",
    "update-required": "update-remote",
    "unsupported-platform": "unsupported-platform",
    "hermes-not-found": "install-hermes",
    "spawn-failed": "reap-and-spawn",
    "ready-timeout": "retry-long-timeout",
    "remote-ownership-contended": "retry-with-token",
}
RETRYABLE = ("timeout", "transient-transport-error", "remote-ownership-contended")

RECOVERY_ACTIONS = (
    "use-previous-path", "attach-only", "refuse-start", "reuse",
    "cancel-forward-redial", "teardown-and-respawn", "retry-probe",
    "retry-forward", "wait-for-update", "reap-and-spawn", "retry-connect",
    "fail-closed",
)


# --------------------------------------------------------------------------- #
# Read-only AST assertions against the pinned sources
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _assigned_value(tree: ast.Module, name: str) -> ast.expr:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return node.value
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return node.value
    raise AssertionError(f"missing literal assignment {name}")


def _assign_literal(tree: ast.Module, name: str) -> Any:
    return ast.literal_eval(_assigned_value(tree, name))


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.name == name:
            return node
    raise AssertionError(f"missing function {name}")


def _segment(path: Path, fn: ast.FunctionDef) -> str:
    return ast.get_source_segment(_source(path), fn) or ""


def _python_assertions() -> None:
    ttree = _module(TRANSPORT)
    assert _assign_literal(ttree, "DEFAULT_CONNECT_TIMEOUT_S") == DEFAULT_CONNECT_TIMEOUT_S
    assert _assign_literal(ttree, "DEFAULT_EXEC_TIMEOUT_S") == DEFAULT_EXEC_TIMEOUT_S
    assert _assign_literal(ttree, "DEFAULT_FORWARD_TIMEOUT_S") == DEFAULT_FORWARD_TIMEOUT_S
    assert _assign_literal(ttree, "REMOTE_PROBE_TIMEOUT_S") == REMOTE_PROBE_TIMEOUT_S
    assert _assign_literal(ttree, "CONTROL_PERSIST_S") == CONTROL_PERSIST_S
    assert _assign_literal(ttree, "SUN_PATH_MAX") == SUN_PATH_MAX
    host = _segment(TRANSPORT, _function(ttree, "_validate_host"))
    for marker in ('host.startswith("-")', "_CONTROL_CHAR_RE.search(host)",
                   're.search(r"\\s", host)', '"," in host', 'host.count(":") < 2',
                   "_IPV6_RE.match(host)", "_HOSTNAME_RE.match(host)"):
        assert marker in host, (marker, host)
    validate = _segment(TRANSPORT, _function(ttree, "validate_ssh_target"))
    assert "type(port) is not int or not 1 <= port <= 65535" in validate, validate
    base = _segment(TRANSPORT, _function(ttree, "base_ssh_options"))
    for marker in ('"BatchMode=yes"', '"StrictHostKeyChecking=accept-new"',
                   '"ExitOnForwardFailure=yes"', '"ControlMaster=auto"',
                   '"ServerAliveInterval=15"'):
        assert marker in base, (marker, base)
    host_args = _segment(TRANSPORT, _function(ttree, "host_args"))
    assert "endpoint.port != 22" in host_args and '"-i"' in host_args, host_args
    forward = _segment(TRANSPORT, _function(ttree, "forward_spec"))
    assert "127.0.0.1:{int(local_port)}" in forward, forward
    classify = _segment(TRANSPORT, _function(ttree, "classify_ssh_error"))
    assert "Order matters" in classify, classify
    for kind in FAILURE_KINDS[:4]:
        assert f'"{kind}"' in classify, (kind, classify)
    messages = _segment(TRANSPORT, _function(ttree, "ssh_error_message"))
    for kind in FAILURE_KINDS[:5]:
        assert f'"{kind}"' in messages, (kind, messages)

    rtree = _module(REMOTE)
    assert _assign_literal(rtree, "LOCKFILE_SCHEMA_VERSION") == LOCKFILE_SCHEMA_VERSION
    assert _assign_literal(rtree, "PROTOCOL_VERSION") == PROTOCOL_VERSION
    assert _assign_literal(rtree, "DEFAULT_READY_TIMEOUT_S") == DEFAULT_READY_TIMEOUT_S
    assert _assign_literal(rtree, "READY_POLL_INTERVAL_S") == 0.75
    assert _assign_literal(rtree, "SUPPORTED_REMOTE_OS") == SUPPORTED_REMOTE_OS
    assert _assign_literal(rtree, "PROBE_VERDICT_ATTEMPTS") == PROBE_VERDICT_ATTEMPTS
    assert _assign_literal(rtree, "REMOTE_NOFILE_SOFT_LIMIT") == REMOTE_NOFILE_SOFT_LIMIT
    assert _assign_literal(rtree, "REMOTE_LOCK_DIR") == "~/.hermes/desktop-ssh"
    remote_src = _source(REMOTE)
    assert r"^[a-z0-9][a-z0-9_-]{0,63}$" in remote_src, remote_src
    profile_arg = _segment(REMOTE, _function(rtree, "backend_profile_arg"))
    for marker in ("profile.strip().lower()", 'name == "default"', "_PROFILE_ID_ARG_RE.match(name)"):
        assert marker in profile_arg, (marker, profile_arg)
    fp = _segment(REMOTE, _function(rtree, "fingerprint_token"))
    assert "hashlib.sha256" in fp and ".hexdigest()[:32]" in fp, fp
    safe_home = _segment(REMOTE, _function(rtree, "assert_safe_remote_home"))
    assert '".." in value' in safe_home and 'rstrip("/")' in safe_home, safe_home
    install_root = _segment(REMOTE, _function(rtree, "remote_install_root"))
    assert "(.*)/profiles/[^/]+" in install_root, install_root
    lock_serves = _segment(REMOTE, _function(rtree, "lock_serves_connect"))
    for marker in ('lock["port"] > 0', 'lock["tokenFingerprint"] == fingerprint_token(reuse_token)',
                   'lock.get("devServer") or ""'):
        assert marker in lock_serves, (marker, lock_serves)
    reuse_proof = _segment(REMOTE, _function(rtree, "classify_ssh_reuse_proof"))
    for marker in ('"authenticated-ok"', '"authenticated-stale"',
                   'proof.get("sshOwnerNonce") == spawn_nonce',
                   'proof.get("runtimeIntact") is not False'):
        assert marker in reuse_proof, (marker, reuse_proof)

    open_forward = _segment(REMOTE, _function(rtree, "open_forward"))
    assert "range(attempts)" in open_forward and "is_forward_bind_collision" in open_forward
    connect = _segment(REMOTE, _function(rtree, "connect"))
    for marker in ("range(3)", "LockfileSkew", "_try_reuse", "_spawn_fresh"):
        assert marker in connect, (marker, connect)
    spawn_prefix = _segment(REMOTE, _function(rtree, "_spawn_payload_prefix"))
    for marker in ("--isolated", "--host 127.0.0.1", "--port 0",
                   "--ssh-session-token-file", "--ssh-owner-nonce",
                   "unset HERMES_DESKTOP_DEV_SERVER", "ulimit -n {REMOTE_NOFILE_SOFT_LIMIT}",
                   "profile_args"):
        assert marker in spawn_prefix, (marker, spawn_prefix)
    build_spawn = _segment(REMOTE, _function(rtree, "build_spawn_command"))
    assert "with_remote_update_mutex" in build_spawn, build_spawn

    ftree = _module(FACADE)
    assert _assign_literal(ftree, "HEALTH_TIMEOUT_S") == HEALTH_TIMEOUT_S
    assert _assign_literal(ftree, "_HTTP_TIMEOUT_S") == 5.0
    facade_src = _source(FACADE)
    for marker in ('for k in ("host", "user", "port", "keyPath", "remoteHermesPath",',
                   '"remoteProfile")', ".hexdigest()[:32]",
                   "existing.fingerprint == _fingerprint(connection)",
                   "_live_reuse(existing)", "_teardown(existing)", "cancel_forward"):
        assert marker in facade_src, (marker, facade_src)

    atree = _module(ATTACH)
    assert _assign_literal(atree, "DISCOVER_TIMEOUT") == DISCOVER_TIMEOUT
    assert len(_assign_literal(atree, "CLIENT_LAUNCH_ENV")) == 14
    attach_fn = _segment(ATTACH, _function(atree, "attach_gateway"))
    for marker in ("start", "recover", "not attachable(receipt)", "ensure_gateway_runtime"):
        assert marker in attach_fn, (marker, attach_fn)
    assert "OpenSSH login" in _assign_literal(atree, "SERVICE_SESSION_START_WARNING")

    programs_src = _source(PROGRAMS)
    for marker in ("CLEAR", "HELD", "UNCERTAIN", "LIVE:%d"):
        assert marker in programs_src, marker

    # TypeScript / doc / AGENTS sources are pinned by literal markers (ast is Python-only).
    ssh_ts = _source(TS_SSH_CONNECTION)
    for marker in ("StrictHostKeyChecking=accept-new", "BatchMode=yes",
                   "never put a password in the host field", "ssh-agent", "ssh-keygen -R"):
        assert marker in ssh_ts, (marker, ssh_ts)
    config_ts = _source(TS_SSH_CONFIG)
    assert "parseSshGOutput" in config_ts and "identityfile" in config_ts, config_ts
    conn_ts = _source(TS_CONNECTION_CONFIG)
    for marker in ("function normAuthMode", "mode === 'oauth' ? 'oauth' : 'token'",
                   "function authModeFromStatus", "auth_required", "function resolveAuthMode"):
        assert marker in conn_ts, (marker, conn_ts)
    oauth_ts = _source(TS_OAUTH_PARTITION)
    assert "persist:" in oauth_ts, oauth_ts
    doc = _source(DOC_CLIENTS)
    for marker in ("Probe first", "windows_service_session", "attach --start --json",
                   "Forward the returned loopback port", "Keep one", "One path per connection",
                   "every dial, including a reconnect"):
        assert marker in doc, (marker, doc)
    assert "Multiplex profile-scoped env reads MUST fail closed" in _source(GATEWAY_AGENTS)
    assert "URL + single-use ticket" in _source(TUI_AGENTS)
    assert "binds the owning profile scope" in _source(ROOT_AGENTS)


def _rust_assertions() -> None:
    src = _source(RUST_CORE)
    for needle in (
        "pub const DEFAULT_SSH_PORT: u32 = 22;",
        "pub const DISCOVER_TIMEOUT: f64 = 5.0;",
        "pub const PROTOCOL_VERSION: u32 = 1;",
        'pub const SSH_AUTH_MODES: [&str; 2] = ["oauth", "token"];',
        'pub const RECOVERY_ACTIONS: [&str; 12] = [',
        "pub const CONNECT_ATTEMPTS: u32 = 3;",
        '("host-key-changed", "verify-host-key")',
        "pub fn target_decision",
        "pub fn auth_decision",
        "pub fn command_decision",
        "pub fn failure_decision",
        "pub fn fingerprint_decision",
        "pub fn recovery_decision",
        "pub fn decide",
        "local_spawn_allowed: false",
        "password_allowed: false",
    ):
        assert needle in src, needle


_python_assertions()
_rust_assertions()


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_ssh.rs
# --------------------------------------------------------------------------- #

def _control_char(value: str) -> bool:
    return any(ord(ch) <= 0x1F or ord(ch) == 0x7F for ch in value)


def _hostname(value: str) -> bool:
    if not value:
        return False
    return all(ch.isascii() and (ch.isalnum() or ch in "._-") for ch in value)


def _ipv6(value: str) -> bool:
    if not value:
        return False
    head, sep, zone = value.partition("%")
    if sep and (not zone or not _hostname(zone)):
        return False
    return bool(head) and all(ch.isascii() and (ch in "0123456789abcdefABCDEF:.") for ch in head)


def _normalize_port(raw: Any) -> int | None:
    if type(raw) is bool:
        return None
    if raw is None or raw == 0 or raw == "":
        raw = DEFAULT_SSH_PORT
    if type(raw) is int:
        return raw if 1 <= raw <= 65535 else None
    if isinstance(raw, str):
        try:
            value = int(raw.strip())
        except ValueError:
            return None
        return value if 1 <= value <= 65535 else None
    return None


def target_decision(facts: dict) -> dict:
    host = str(facts.get("host") or "")
    user = str(facts.get("user") or "")
    key_path = str(facts.get("key_path") or "")
    port = _normalize_port(facts.get("port"))
    if not host:
        reason = "host-required"
    elif host.startswith("-"):
        reason = "host-leading-dash"
    elif _control_char(host):
        reason = "host-control-chars"
    elif any(ch.isspace() for ch in host):
        reason = "host-whitespace"
    elif "," in host:
        reason = "host-comma"
    elif ":" in host and (host.count(":") < 2 or not _ipv6(host)):
        reason = "host-colon"
    elif ":" not in host and not _hostname(host):
        reason = "host-invalid"
    elif _control_char(user):
        reason = "user-control-chars"
    elif user.startswith("-"):
        reason = "user-leading-dash"
    elif any(ch.isspace() for ch in user) or "@" in user:
        reason = "user-whitespace-or-at"
    elif port is None:
        reason = "port-invalid"
    elif _control_char(key_path):
        reason = "key-control-chars"
    elif key_path.startswith("-"):
        reason = "key-leading-dash"
    else:
        reason = "ok"
    host_args: list[str] = []
    if port is not None and port != DEFAULT_SSH_PORT:
        host_args += ["-p", str(port)]
    if key_path:
        host_args += ["-i", key_path]
    return {
        "host": host,
        "user": user,
        "port": port if port is not None else 0,
        "target": f"{user}@{host}" if user else host,
        "host_args": host_args,
        "batch_mode": True,
        "host_key_policy": "accept-new",
        "forward_bind": "127.0.0.1",
        "valid": reason == "ok",
        "reason": reason,
    }


def _norm_auth(mode: str) -> str:
    return "oauth" if mode == "oauth" else "token"


def _resolve_auth(explicit: str, existing: str) -> str:
    if explicit == "oauth":
        return "oauth"
    if explicit == "token":
        return "token"
    return "oauth" if existing == "oauth" else "token"


def auth_decision(facts: dict) -> dict:
    kind = str(facts.get("kind") or "")
    explicit = str(facts.get("auth_mode") or "")
    stored = str(facts.get("stored_auth_mode") or "")
    key_path = str(facts.get("key_path") or "")
    status_present = bool(facts.get("status_present", False))
    status_required = bool(facts.get("status_auth_required", False))
    service_session = bool(facts.get("windows_service_session", False))
    status_mode = "oauth" if status_present and status_required else "token"
    base = stored or status_mode
    if kind == "cloud":
        # A stored cloud entry left on token auth reads back as oauth (#89529).
        resolved = "oauth"
    elif kind == "remote":
        resolved = _resolve_auth(explicit, base)
    else:
        resolved = "none"
    if kind == "ssh":
        credential = "key" if key_path else "agent"
    elif kind == "cloud":
        credential = "oauth"
    elif kind == "remote":
        credential = _norm_auth(resolved)
    else:
        credential = "none"
    oauth = resolved == "oauth"
    return {
        "credential": credential,
        "resolved_auth_mode": resolved,
        "interactive_allowed": False,
        "password_allowed": False,
        "fresh_ticket_each_dial": oauth,
        "reauth_on_confirmed_401_403": oauth,
        "start_allowed": kind in ("ssh", "remote", "cloud") and not service_session,
        "reason": "ok" if kind in ("ssh", "remote", "cloud", "local") else "unsupported-kind",
    }


def _backend_profile_arg(profile: Any) -> str:
    if not isinstance(profile, str):
        return ""
    name = profile.strip().lower()
    if not name:
        return ""
    return name if name == "default" or __import__("re").fullmatch(PROFILE_ID_RE, name) else ""


def _assert_safe_remote_home(home: Any) -> str:
    import re
    value = str(home or "").strip()
    if not re.fullmatch(SAFE_HOME_RE, value) or ".." in value:
        return ""
    return value.rstrip("/")


def _remote_install_root(home: str) -> str:
    import re
    match = re.fullmatch(r"(.*)/profiles/[^/]+", home)
    return match.group(1) if match else home


def _shq(value: str) -> str:
    return "'" + value.replace("'", "'\\''") + "'"


def _expand_remote_path(path: str) -> str:
    if path == "~":
        return '"$HOME"'
    if path.startswith("~/"):
        return '"$HOME"' + _shq(path[1:])
    return _shq(path)


def command_decision(facts: dict) -> dict:
    profile_arg = _backend_profile_arg(facts.get("profile"))
    home = _assert_safe_remote_home(facts.get("hermes_home"))
    nonce = str(facts.get("nonce") or "")
    ownership = str(facts.get("ownership_id") or "")
    token_path = str(facts.get("token_file_path") or "")
    if not home:
        reason = "unsafe-remote-home"
    elif not __import__("re").fullmatch(NONCE_RE, nonce):
        reason = "invalid-nonce"
    elif not __import__("re").fullmatch(OWNERSHIP_RE, ownership):
        reason = "invalid-ownership-id"
    else:
        reason = "ok"
    args: list[str] = []
    if reason == "ok":
        if profile_arg:
            args += ["--profile", profile_arg]
        args += ["serve", "--isolated", "--host", "127.0.0.1", "--port", "0",
                 "--ssh-session-token-file", token_path, "--ssh-owner-nonce", nonce]
    serve_index = args.index("serve") if "serve" in args else -1
    profile_index = args.index("--profile") if "--profile" in args else -1
    return {
        "profile_arg": profile_arg,
        "profile_arg_valid": bool(profile_arg),
        "hermes_home": home,
        "install_root": _remote_install_root(home) if home else "",
        "home_expansion": _expand_remote_path(home) if home else "",
        "args": args,
        "profile_before_serve": profile_index >= 0 and serve_index >= 0 and profile_index < serve_index,
        "loopback_host": "127.0.0.1",
        "port_zero": "--port" in args and "0" in args,
        "isolated": "--isolated" in args,
        "nofile_soft_limit": REMOTE_NOFILE_SOFT_LIMIT,
        "dev_server_cleared": True,
        "dev_server_forwarded": False,
        "update_mutex": True,
        "reason": reason,
    }


def failure_decision(facts: dict) -> dict:
    if facts.get("host_key_changed"):
        kind = "host-key-changed"
    elif facts.get("interactive_auth"):
        kind = "interactive-auth"
    elif facts.get("auth_failed"):
        kind = "auth-failed"
    elif facts.get("unreachable"):
        kind = "unreachable"
    elif facts.get("signal_death_empty_stderr"):
        kind = "unknown"
    elif facts.get("timeout"):
        kind = "timeout"
    elif facts.get("skew"):
        kind = "remote-lockfile-skew"
    elif facts.get("update_in_progress"):
        kind = "update-in-progress"
    elif facts.get("update_required"):
        kind = "update-required"
    elif facts.get("unsupported_platform"):
        kind = "unsupported-platform"
    elif facts.get("hermes_not_found"):
        kind = "hermes-not-found"
    elif facts.get("profile_missing") or facts.get("spawn_failed") or facts.get("pid_exited"):
        kind = "spawn-failed"
    elif facts.get("ready_timeout"):
        kind = "ready-timeout"
    elif facts.get("ownership_contended"):
        kind = "remote-ownership-contended"
    elif facts.get("transport_error"):
        kind = "transient-transport-error"
    else:
        kind = "unknown"
    return {
        "kind": kind,
        "remedy": REMEDIES[kind],
        "retryable": kind in RETRYABLE,
        "remote_only": True,
        "local_spawn_allowed": False,
    }


def fingerprint_decision(facts: dict) -> dict:
    proof_ok = bool(facts.get("proof_ok", False))
    nonce_match = bool(facts.get("proof_nonce_match", False))
    protocol_match = bool(facts.get("proof_protocol_match", False))
    runtime_intact = facts.get("proof_runtime_intact", True)
    proof = "authenticated-ok" if (
        proof_ok and nonce_match and protocol_match and runtime_intact is not False
    ) else "authenticated-stale"
    lock_port = int(facts.get("lock_port", 0) or 0)
    lock_profile = str(facts.get("lock_profile") or "")
    lock_hpath = str(facts.get("lock_hermes_path") or "")
    lock_hhome = str(facts.get("lock_hermes_home") or "")
    lock_dev = str(facts.get("lock_dev_server") or "")
    lock_fp = str(facts.get("lock_token_fingerprint") or "")
    cand_profile = str(facts.get("candidate_profile") or "")
    cand_hpath = str(facts.get("candidate_hermes_path") or "")
    cand_hhome = str(facts.get("candidate_hermes_home") or "")
    cand_fp = str(facts.get("candidate_token_fingerprint") or "")
    serves = (lock_port > 0 and lock_profile == cand_profile and bool(cand_fp)
              and lock_fp == cand_fp and lock_hpath == cand_hpath
              and lock_hhome == cand_hhome and lock_dev == "")
    instance_match = bool(facts.get("instance_id_match", False))
    confirmed = bool(facts.get("confirmed_401_403", False))
    mode = str(facts.get("auth_mode") or "")
    changed = lock_fp != cand_fp
    if not instance_match:
        reason = "instance-replaced"
    elif confirmed and mode == "oauth":
        reason = "auth-expired"
    elif proof == "authenticated-stale":
        reason = "authenticated-stale"
    elif changed:
        reason = "token-fingerprint-changed"
    elif not serves:
        reason = "not-serving-connect"
    else:
        reason = "authenticated-ok"
    reauth = confirmed and mode == "oauth"
    return {
        "reuse_proof": proof,
        "lock_serves_connect": serves,
        "fingerprint_changed": changed,
        "reauth_required": reauth,
        "attach_again": (not instance_match) or proof == "authenticated-stale" or (confirmed and mode != "oauth"),
        "reuse_allowed": reason == "authenticated-ok",
        "reason": reason,
    }


def recovery_decision(facts: dict) -> dict:
    probe_succeeded = bool(facts.get("probe_succeeded", False))
    path_mixed = bool(facts.get("path_mixed", False))
    service_session = bool(facts.get("windows_service_session", False))
    fp_same = bool(facts.get("fingerprint_same", False))
    live_reuse = bool(facts.get("live_reuse_ok", False))
    probe_indeterminate = bool(facts.get("probe_verdict_indeterminate", False))
    forward_collision = bool(facts.get("forward_collision", False))
    update_clear = bool(facts.get("update_clear", True))
    ownership_verified = bool(facts.get("ownership_verified", False))
    owner_alive = bool(facts.get("owner_alive", False))
    start_requested = bool(facts.get("start_requested", False))
    attempt = int(facts.get("attempt", 0) or 0)
    probe_attempt = int(facts.get("probe_attempt", 0) or 0)

    if probe_succeeded and path_mixed:
        action, reason = "fail-closed", "one-path-per-connection"
    elif not probe_succeeded:
        action, reason = "use-previous-path", "probe-first"
    elif service_session and not owner_alive:
        action, reason = "refuse-start", "service-session-attach-only"
    elif service_session:
        action, reason = "attach-only", "service-session-attach-only"
    elif not fp_same:
        action, reason = "teardown-and-respawn", "fingerprint-changed"
    elif live_reuse:
        action, reason = "reuse", "live"
    elif probe_indeterminate and probe_attempt < PROBE_VERDICT_ATTEMPTS:
        action, reason = "retry-probe", "retry"
    elif forward_collision and attempt < FORWARD_BIND_ATTEMPTS:
        action, reason = "retry-forward", "retry"
    elif not update_clear:
        action, reason = "wait-for-update", "update-in-progress"
    elif not ownership_verified or not owner_alive:
        action, reason = "reap-and-spawn", "foreign-or-dead-owner"
    elif attempt < CONNECT_ATTEMPTS:
        # A same-target stale tunnel cancels only its forward and redials the master;
        # later connect-loop passes are plain bounded retries.
        if attempt == 0:
            action, reason = "cancel-forward-redial", "cancel-forward"
        else:
            action, reason = "retry-connect", "retry"
    else:
        action, reason = "fail-closed", "exhausted"
    if action == "retry-forward":
        retries = FORWARD_BIND_ATTEMPTS - attempt
    elif action in ("retry-connect", "retry-probe"):
        retries = CONNECT_ATTEMPTS - attempt if action == "retry-connect" else PROBE_VERDICT_ATTEMPTS - probe_attempt
    else:
        retries = 0
    return {
        "action": action,
        "retries_remaining": retries,
        "start_allowed": probe_succeeded and start_requested and not service_session,
        "local_spawn_allowed": False,
        "reason": reason,
    }


def decide(facts: dict) -> dict:
    return {
        "target": target_decision(facts["target"]),
        "auth": auth_decision(facts["auth"]),
        "command": command_decision(facts["command"]),
        "failure": failure_decision(facts["failure"]),
        "fingerprint": fingerprint_decision(facts["fingerprint"]),
        "recovery": recovery_decision(facts["recovery"]),
    }


# --------------------------------------------------------------------------- #
# Deterministic cases
# --------------------------------------------------------------------------- #

def _base_facts() -> dict:
    return {
        "target": {"host": "build.example", "user": "deploy", "port": 22, "key_path": ""},
        "auth": {"kind": "ssh", "auth_mode": "", "stored_auth_mode": "", "key_path": "",
                 "status_present": False, "status_auth_required": False,
                 "windows_service_session": False},
        "command": {"profile": "default", "remote_hermes_path": "~/.local/bin/hermes",
                    "hermes_home": "~/.hermes", "token_file_path":
                    "~/.hermes/desktop-ssh/0123456789abcdef0123456789abcdef/0011223344556677.token",
                    "nonce": "0011223344556677", "ownership_id": "0123456789abcdef0123456789abcdef",
                    "dev_server": ""},
        "failure": {},
        "fingerprint": {"lock_port": 8421, "lock_profile": "default",
                        "lock_hermes_path": "~/.local/bin/hermes", "lock_hermes_home": "~/.hermes",
                        "lock_dev_server": "", "lock_token_fingerprint": "a" * 32,
                        "candidate_profile": "default", "candidate_hermes_path": "~/.local/bin/hermes",
                        "candidate_hermes_home": "~/.hermes", "candidate_token_fingerprint": "a" * 32,
                        "proof_ok": True, "proof_nonce_match": True, "proof_protocol_match": True,
                        "proof_runtime_intact": True, "instance_id_match": True,
                        "auth_mode": "token", "confirmed_401_403": False},
        "recovery": {"probe_succeeded": True, "path_mixed": False, "windows_service_session": False,
                     "fingerprint_same": True, "live_reuse_ok": True,
                     "probe_verdict_indeterminate": False, "forward_collision": False,
                     "update_clear": True, "ownership_verified": True, "owner_alive": True,
                     "start_requested": True, "attempt": 0, "probe_attempt": 0},
    }


def _case(cases: list[dict], name: str, case_kind: str, group: str, **overrides: Any) -> None:
    facts = _base_facts()
    facts[group].update(overrides)
    cases.append({
        "id": name,
        "kind": case_kind,
        "facts": facts,
        "expected": decide(facts),
    })


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # 1. target normalization / validation
    _case(cases, "target_valid_ipv4", "target", "target", host="10.0.0.5", user="", port=22)
    _case(cases, "target_valid_user", "target", "target", host="build.example", user="deploy", port=2222,
          key_path="~/.ssh/id_ed25519")
    _case(cases, "target_valid_ipv6", "target", "target", host="2001:db8::1", user="", port=22)
    _case(cases, "target_ipv6_zoned", "target", "target", host="fe80::1%eth0", user="", port=22)
    _case(cases, "target_default_port", "target", "target", host="build.example", user="", port=0)
    _case(cases, "target_port_string", "target", "target", host="build.example", user="", port="2222")
    _case(cases, "target_leading_dash", "target", "target", host="-oProxyCommand=evil")
    _case(cases, "target_control_char", "target", "target", host="host\x00x")
    _case(cases, "target_whitespace", "target", "target", host="bad host")
    _case(cases, "target_comma", "target", "target", host="host1,host2")
    _case(cases, "target_single_colon", "target", "target", host="host:2222")
    _case(cases, "target_bad_port", "target", "target", host="build.example", port="22.5")
    _case(cases, "target_user_at", "target", "target", host="build.example", user="a@b")
    _case(cases, "target_key_dash", "target", "target", host="build.example", key_path="-i/etc/passwd")
    _case(cases, "target_empty_host", "target", "target", host="")

    # 2. auth mode selection
    _case(cases, "auth_ssh_key", "auth", "auth", kind="ssh", key_path="~/.ssh/id_ed25519")
    _case(cases, "auth_ssh_agent", "auth", "auth", kind="ssh", key_path="")
    _case(cases, "auth_cloud_oauth", "auth", "auth", kind="cloud")
    _case(cases, "auth_remote_token", "auth", "auth", kind="remote", auth_mode="token")
    _case(cases, "auth_remote_explicit_oauth", "auth", "auth", kind="remote", auth_mode="oauth")
    _case(cases, "auth_remote_status_oauth", "auth", "auth", kind="remote", status_present=True,
          status_auth_required=True)
    _case(cases, "auth_remote_inherit_oauth", "auth", "auth", kind="remote", stored_auth_mode="oauth")
    _case(cases, "auth_service_session", "auth", "auth", kind="ssh", windows_service_session=True)
    _case(cases, "auth_unknown_kind", "auth", "auth", kind="gadget")

    # 3. command construction with profile HERMES_HOME
    _case(cases, "command_default_profile", "command", "command")
    _case(cases, "command_named_profile", "command", "command", profile="research")
    _case(cases, "command_profile_normalized", "command", "command", profile="  Research  ")
    _case(cases, "command_profile_home", "command", "command",
          hermes_home="/home/deploy/.hermes/profiles/research")
    _case(cases, "command_unsafe_home", "command", "command", hermes_home="../etc")
    _case(cases, "command_invalid_nonce", "command", "command", nonce="BADNONCE")
    _case(cases, "command_invalid_ownership", "command", "command", ownership_id="xyz")
    _case(cases, "command_dev_server", "command", "command", dev_server="http://localhost:5173")

    # 4. remote failure classification (never local spawn)
    for name, signal in (
        ("failure_host_key", "host_key_changed"),
        ("failure_interactive", "interactive_auth"),
        ("failure_auth", "auth_failed"),
        ("failure_unreachable", "unreachable"),
        ("failure_timeout", "timeout"),
        ("failure_signal_death", "signal_death_empty_stderr"),
        ("failure_skew", "skew"),
        ("failure_update_in_progress", "update_in_progress"),
        ("failure_update_required", "update_required"),
        ("failure_unsupported_platform", "unsupported_platform"),
        ("failure_hermes_not_found", "hermes_not_found"),
        ("failure_profile_missing", "profile_missing"),
        ("failure_spawn", "spawn_failed"),
        ("failure_ready_timeout", "ready_timeout"),
        ("failure_contended", "ownership_contended"),
        ("failure_transport", "transport_error"),
    ):
        _case(cases, name, "failure", "failure", **{signal: True})
    _case(cases, "failure_host_key_before_auth", "failure", "failure",
          host_key_changed=True, auth_failed=True, unreachable=True)
    _case(cases, "failure_unknown", "failure", "failure")

    # 5. credential fingerprint / reuse proof
    _case(cases, "fp_reuse_ok", "fingerprint", "fingerprint")
    _case(cases, "fp_stale_proof", "fingerprint", "fingerprint", proof_ok=False)
    _case(cases, "fp_protocol_mismatch", "fingerprint", "fingerprint", proof_protocol_match=False)
    _case(cases, "fp_runtime_intact_unknown", "fingerprint", "fingerprint", proof_runtime_intact=None)
    _case(cases, "fp_token_changed", "fingerprint", "fingerprint",
          candidate_token_fingerprint="b" * 32)
    _case(cases, "fp_instance_replaced", "fingerprint", "fingerprint", instance_id_match=False)
    _case(cases, "fp_oauth_401", "fingerprint", "fingerprint", auth_mode="oauth", confirmed_401_403=True)
    _case(cases, "fp_token_401", "fingerprint", "fingerprint", confirmed_401_403=True)
    _case(cases, "fp_dev_server_set", "fingerprint", "fingerprint", lock_dev_server="http://localhost:5173")

    # 6. connection ordering / reconnect recovery gates
    _case(cases, "recovery_probe_first", "recovery", "recovery", probe_succeeded=False)
    _case(cases, "recovery_path_mixed", "recovery", "recovery", path_mixed=True)
    _case(cases, "recovery_service_session_start", "recovery", "recovery", windows_service_session=True)
    _case(cases, "recovery_service_session_absent", "recovery", "recovery",
          windows_service_session=True, owner_alive=False)
    _case(cases, "recovery_live", "recovery", "recovery")
    _case(cases, "recovery_stale_forward", "recovery", "recovery", live_reuse_ok=False)
    _case(cases, "recovery_fingerprint_changed", "recovery", "recovery", fingerprint_same=False,
          live_reuse_ok=False)
    _case(cases, "recovery_probe_indeterminate", "recovery", "recovery", live_reuse_ok=False,
          probe_verdict_indeterminate=True, probe_attempt=1)
    _case(cases, "recovery_forward_collision", "recovery", "recovery", live_reuse_ok=False,
          forward_collision=True, attempt=1)
    _case(cases, "recovery_update_in_progress", "recovery", "recovery", live_reuse_ok=False,
          update_clear=False)
    _case(cases, "recovery_foreign_owner", "recovery", "recovery", live_reuse_ok=False,
          ownership_verified=False)
    _case(cases, "recovery_retry_connect", "recovery", "recovery", live_reuse_ok=False, attempt=1)
    _case(cases, "recovery_exhausted", "recovery", "recovery", live_reuse_ok=False, attempt=3)

    return cases


def build_fixture() -> dict[str, Any]:
    _python_assertions()
    _rust_assertions()
    return {
        "schema": "hermes-gateway-ssh-v1",
        "sources": [
            "hermes_cli/gateway_connections_ssh_transport.py::validate_ssh_target/base_ssh_options/classify_ssh_error",
            "hermes_cli/gateway_connections_ssh_remote.py::fingerprint_token/lock_serves_connect/connect/build_spawn_command",
            "hermes_cli/gateway_connections_ssh.py::_fingerprint/ensure_tunnel/ownership_id",
            "hermes_cli/gateway_runtime_attach.py::attach_gateway/DISCOVER_TIMEOUT",
            "hermes_cli/gateway_connections_ssh_programs.py::REMOTE_MARKER_GATE_PY verdicts",
            "apps/desktop/electron/ssh-connection.ts::BatchMode/accept-new/host-field redaction",
            "apps/desktop/electron/ssh-config.ts::parseSshGOutput",
            "apps/desktop/electron/connection-config.ts::normAuthMode/authModeFromStatus/resolveAuthMode",
            "apps/desktop/electron/oauth-partition.ts::persist partition",
            "website/docs/developer-guide/gateway-ssh-clients.md::Client rules 1-6",
            "gateway/AGENTS.md::Multiplex profile-scoped env reads MUST fail closed",
            "tui_gateway/AGENTS.md::URL + single-use ticket attach",
            "AGENTS.md::binds the owning profile scope",
            "rust/hermes_backend/src/gateway_ssh.rs",
        ],
        "case_kinds": ["target", "auth", "command", "failure", "fingerprint", "recovery"],
        "constants": {
            "default_ssh_port": DEFAULT_SSH_PORT,
            "connect_timeout_s": DEFAULT_CONNECT_TIMEOUT_S,
            "exec_timeout_s": DEFAULT_EXEC_TIMEOUT_S,
            "forward_timeout_s": DEFAULT_FORWARD_TIMEOUT_S,
            "remote_probe_timeout_s": REMOTE_PROBE_TIMEOUT_S,
            "control_persist_s": CONTROL_PERSIST_S,
            "sun_path_max": SUN_PATH_MAX,
            "health_timeout_s": HEALTH_TIMEOUT_S,
            "discover_timeout": DISCOVER_TIMEOUT,
            "protocol_version": PROTOCOL_VERSION,
            "lockfile_schema_version": LOCKFILE_SCHEMA_VERSION,
            "ready_timeout_s": DEFAULT_READY_TIMEOUT_S,
            "probe_verdict_attempts": PROBE_VERDICT_ATTEMPTS,
            "connect_attempts": CONNECT_ATTEMPTS,
            "forward_bind_attempts": FORWARD_BIND_ATTEMPTS,
            "nofile_soft_limit": REMOTE_NOFILE_SOFT_LIMIT,
        },
        "failure_kinds": list(FAILURE_KINDS),
        "recovery_actions": list(RECOVERY_ACTIONS),
        "cases": build_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    kinds: dict[str, int] = {}
    for case in fixture["cases"]:
        kinds[case["kind"]] = kinds.get(case["kind"], 0) + 1
    print(f"wrote {OUT}: {len(fixture['cases'])} cases ({kinds})")


if __name__ == "__main__":
    main()
