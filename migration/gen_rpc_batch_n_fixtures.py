"""Generate golden wire fixtures for the F6-RPC-N read-only / no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_n_fixtures.py

``migration/fixtures/contracts/rpc_batch_n.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_n_parity.py``
and the Rust byte-parity gate in ``rpc_batch_n_parity.rs``.

Every payload is captured from the REAL registered Python handler, called in
process against a fresh temporary Hermes home with the documented probe params
below. Each raw handler result is validated through its declared Pydantic
``Result`` model before it is dumped, so the pinned bytes are exactly the
model's canonical wire shape — never hand-written JSON. Every probe selects a
deterministic clean-home / fail-open / no-op snapshot: an empty toolset-change
probe, an MCP add/test/set-key/remove cycle against a fixed stdio server, a
single clean project, a pinned headless-display host, a fake process registry,
two fixed spawn-tree snapshots, a fake unlockable vault backend and a clean
vault store. Host lookups the gateway touches — the hosted-room store,
thumbnail framebuffer, inline-image mode, wall clock, the display runtime and
lease manager, the process registry, the vault backend inventory, the MCP
probe and the spawn-tree root — are pinned to documented clean-home snapshots
so the fixture is reproducible across sibling generator imports. The few
unavoidable echo / generated stamps (project id, install profile key, saved
spawn-tree path and vault id) are pinned explicitly *after* validation,
exactly as in ``gen_rpc_batch_g_fixtures.py``. No install id, cwd, process
epoch, live account or host fact is invented; stateful and host-dependent paths
stay Python-only.

``migration/test_rpc_batch_n_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
from contextlib import ExitStack, contextmanager
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_n.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-N).
# The MCP entries are ordered add -> test -> set_api_key -> remove so each probe
# sees the fixed server the previous one installed.
IMPLEMENTED_METHODS = (
    "tools.configure",
    "mcp.servers.add",
    "mcp.servers.test",
    "mcp.servers.set_api_key",
    "mcp.servers.remove",
    "projects.create",
    "display.install",
    "display.start",
    "display.observe",
    "display.lease.acquire",
    "process.kill",
    "spawn_tree.save",
    "spawn_tree.load",
    "vault.unlock",
    "vault.add",
)

# One fixed, empty live-session id/key and fixed probe facts: no process,
# session, server, vault item or project can ever match a live one.
_FIXED_SESSION_ID = "fixed-probe-session"
_FIXED_SESSION_KEY = "fixed-probe-key"
_ABSENT_TOOLSET = "nonexistent-toolset-xyz"
_FIXED_MCP_NAME = "probe-server"
_FIXED_PROJECT_NAME = "Probe Project"
_FIXED_VIEWER_ID = "fixed-viewer"
_FIXED_PROCESS_ID = "probe-pid"
_FIXED_SPAWN_SESSION = "probe-spawn"

# Fixed clean-home timestamp (s/ms) for host lookups that read the wall clock.
_FIXED_TIME = 1_700_000_000

# Fixed display host snapshot: a supported-but-not-installed, not-running
# headless desktop with an agent lease held since the fixed instant.
_LEASE = {
    "holder": "agent",
    "since": float(_FIXED_TIME),
    "epoch": 0,
    "reason": "",
}
_DISPLAY_SNAPSHOT = {
    "profile": "default",
    "supported": True,
    "installed": False,
    "missing": ["Xvfb"],
    "running": False,
    "pid": None,
    "display": None,
    "socket": None,
    "geometry": "1280x800",
    "install_command": None,
    "browser": None,
    "blocker": None,
    "memory_available_mb": None,
    "memory_limit_mb": None,
    "placement": "gateway",
    "image_switch": None,
    "lease": dict(_LEASE),
    "profile_key": "fixed-profile-key",
}
_FIXED_INSTALL_COMMAND = "apt-get install probe"
_FIXED_SPAWN_SNAPSHOT = {
    "session_id": _FIXED_SPAWN_SESSION,
    "started_at": float(_FIXED_TIME),
    "finished_at": float(_FIXED_TIME),
    "label": "probe-label",
    "subagents": [],
}
_MCP_PROBE_ERROR = "probe backend unavailable"

# Unavoidable generated / host-derived stamps, pinned AFTER validation.
_FIXED_PROJECT_ID = "p_probe0000"
_FIXED_VAULT_ID = "vault_probe0000"
_FIXED_INSTALL_PROFILE_KEY = "fixed-install-profile-key"
_FIXED_SPAWN_PATH = "spawn-trees/probe-spawn/20231114T221320.json"
_FIXED_ENABLED_TOOLSETS = [
    "browser", "clarify", "code_execution", "computer_use", "connections",
    "cronjob", "delegation", "file", "image_gen", "memory", "session_search",
    "skills", "terminal", "todo", "tts", "vision", "web",
]


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


@contextmanager
def _clean_db(home: Path):
    """A real, empty persistence store rooted at the probe's clean home."""
    from persistence_assembly import open_persistence, profile_scope

    db = open_persistence(profile_scope(home=home), eager=True)
    try:
        yield db
    finally:
        try:
            db.close()
        except Exception:  # health: allow BLE001 -- best-effort close of a temp store
            pass


class _FakeProcess:
    session_key = _FIXED_SESSION_KEY
    command = "probe-process"
    status = "running"
    pid = 4242


class _FakeProcessRegistry:
    def get(self, process_id):
        return _FakeProcess() if process_id == _FIXED_PROCESS_ID else None

    def kill_process(self, process_id):
        return {
            "status": "killed",
            "session_id": _FIXED_SESSION_ID,
            "command": "probe-process",
            "exit_code": 0,
            "completion_reason": "killed",
            "termination_source": "rpc",
            "output": "",
            "error": None,
        }


class _FakeVaultBackend:
    name = "probe-manager"
    needs_unlock = True

    def unlock(self, password):
        return None


def _raise_mcp_probe_error(*args, **kwargs):
    raise RuntimeError(_MCP_PROBE_ERROR)


def build_fixtures() -> dict[str, str]:
    """Return {filename: exact file text} without touching the filesystem."""
    from hermes_constants import reset_hermes_home_override, set_hermes_home_override
    from tui_gateway.contracts.registry import METHODS

    for name in IMPLEMENTED_METHODS:
        if name not in METHODS:
            raise RuntimeError(f"{name} is not in the pinned method catalog")

    payloads: dict[str, dict] = {}
    token = None
    try:
        # Pin a hermetic home BEFORE importing the gateway so every bound
        # handler resolves config/state under the clean profile. Force the
        # test isolation guard too so stateful reads never reach a production
        # store.
        clean_home = Path(tempfile.mkdtemp(prefix="hermes-rpc-n-"))
        token = set_hermes_home_override(clean_home)
        import tui_gateway.server as server

        # The canonical probe params. The Rust handler ignores params and
        # always serves the pinned snapshot; these are the exact inputs whose
        # real Python result the snapshot records.
        probe_params = {
            "tools.configure": {"action": "enable", "names": [_ABSENT_TOOLSET]},
            "mcp.servers.add": {
                "name": _FIXED_MCP_NAME,
                "config": {"command": "echo", "args": ["x"]},
            },
            "mcp.servers.test": {"name": _FIXED_MCP_NAME},
            "mcp.servers.set_api_key": {"name": _FIXED_MCP_NAME, "value": "probe-key"},
            "mcp.servers.remove": {"name": _FIXED_MCP_NAME},
            "projects.create": {"name": _FIXED_PROJECT_NAME},
            "display.install": {},
            "display.start": {},
            "display.observe": {},
            "display.lease.acquire": {"viewer_id": _FIXED_VIEWER_ID},
            "process.kill": {"session_id": _FIXED_SESSION_ID, "process_id": _FIXED_PROCESS_ID},
            "spawn_tree.save": {
                "subagents": [{"id": "probe-sub"}],
                "session_id": _FIXED_SPAWN_SESSION,
                "started_at": _FIXED_TIME,
                "finished_at": _FIXED_TIME,
                "label": _FIXED_SPAWN_SNAPSHOT["label"],
            },
            "spawn_tree.load": {"path": "__pinned_at_runtime__"},
            "vault.unlock": {"name": "probe-manager", "password": "probe"},
            "vault.add": {
                "kind": "login",
                "label": "Probe",
                "origin": "https://example.invalid",
                "secret": {"identifier_type": "username", "identifier": "u", "password": "p"},
            },
        }

        # A minimal, empty live-session record. These handlers only consult
        # the session's key/home/cwd and empty state — all clean-home facts,
        # no agent. Fixed so no live process/session can ever match.
        session = {
            "agent": None,
            "session_key": _FIXED_SESSION_KEY,
            "history": [],
            "history_lock": threading.Lock(),
            "history_version": 0,
            "inflight_turn": None,
            "created_at": float(_FIXED_TIME),
            "last_active": float(_FIXED_TIME),
            "running": False,
            "attached_images": [],
            "image_counter": 0,
            "cwd": str(clean_home),
            "explicit_cwd": False,
            "cols": 80,
            "slash_worker": None,
            "show_reasoning": False,
            "source": "cli",
            "tool_progress_mode": "default",
            "edit_snapshots": {},
            "tool_started_at": {},
            "profile_home": str(clean_home),
            "model_override": None,
            "transport": object(),
            "auth_user_id": None,
        }

        def resolve_authority(sid, params=None):
            return (object(), session)

        spawn_root = clean_home / "spawn-trees"
        spawn_root.mkdir(parents=True, exist_ok=True)
        snapshot_path = spawn_root / "probe.json"
        snapshot_path.write_text(
            json.dumps(_FIXED_SPAWN_SNAPSHOT, ensure_ascii=False), encoding="utf-8"
        )
        probe_params["spawn_tree.load"] = {"path": str(snapshot_path)}

        clean_patches = (
            patch.dict(os.environ, {"HERMES_TEST_ISOLATION": "1"}),
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            patch("time.time", lambda: float(_FIXED_TIME)),
            # Fixed empty live-session registry + steering authority.
            patch.object(server, "_sessions", {_FIXED_SESSION_ID: session}),
            patch.object(server, "_current_session_steer_authority", resolve_authority),
            # Empty, file-backed store under the clean home for stateful reads.
            patch.object(server, "_profile_db", lambda *a, **k: _clean_db(clean_home)),
            # Headless-display host: a fixed snapshot, a no-op start, a fixed
            # RFB socket/ticket/viewer and a fixed lease. These are the names
            # the bound handlers look up on ``server``.
            patch.object(server, "_display_snapshot", lambda: dict(_DISPLAY_SNAPSHOT)),
            patch("tools.bot_desktop.runtime.start", lambda *a, **k: None),
            patch("tools.bot_desktop.runtime.rfb_socket_path", lambda *a, **k: "/tmp/fixed.rfb"),
            patch("tools.bot_desktop.runtime.sandbox_screen_running", lambda *a, **k: False),
            patch.object(server, "_mint_viewer_id", lambda requested: _FIXED_VIEWER_ID),
            patch.object(server, "_foreign_viewer_id", lambda rid, vid: None),
            patch("hermes_cli.dashboard_auth.ws_tickets.mint_ticket", lambda **k: "fixed-ticket"),
            patch("tools.bot_desktop.lease.acquire", lambda *a, **k: object()),
            patch("tools.bot_desktop.lease.public_view", lambda *a, **k: dict(_LEASE)),
            patch("tools.bot_desktop.runtime.is_supported_host", lambda *a, **k: True),
            patch("tools.bot_desktop.runtime.in_sandbox", lambda *a, **k: False),
            patch("tools.bot_desktop.runtime.install_command", lambda *a, **k: _FIXED_INSTALL_COMMAND),
            patch("tools.bot_desktop.install.claim", lambda *a, **k: None),
            # The install runs on a background thread; make its body a no-op so
            # no package manager is ever invoked on the recording machine.
            patch("tools.bot_desktop.install.install_packages", lambda *a, **k: 0),
            # No live process registry: a fixed process whose session key
            # matches the probe session, killed with a fixed snapshot.
            patch("tools.process_registry.process_registry", _FakeProcessRegistry()),
            # No live vault backends: one fake unlockable manager.
            patch("agent.vault_backends.enabled_backends", lambda *a, **k: [_FakeVaultBackend()]),
            # No live MCP backend: the probe always fails with a fixed message.
            patch("hermes_cli.mcp_config._probe_single_server", _raise_mcp_probe_error),
            # Spawn-tree snapshots live under the clean home only.
            patch.object(server, "_spawn_trees_root", lambda: spawn_root),
        )

        with ExitStack() as stack:
            for patcher in clean_patches:
                stack.enter_context(patcher)
            for name in IMPLEMENTED_METHODS:
                handler = server._methods.get(name)
                if handler is None:
                    raise RuntimeError(f"{name} has no registered Python handler")
                response = handler(1, dict(probe_params[name]))
                if "error" in response:
                    raise RuntimeError(f"{name} probe returned an error: {response['error']}")
                result = METHODS[name].result
                payloads[name] = _wire(result.model_validate(response["result"]))
    finally:
        if token is not None:
            reset_hermes_home_override(token)

    # Pin the unavoidable generated / host-derived stamps explicitly AFTER
    # validation, as in gen_rpc_batch_g_fixtures.py. A sibling generator that
    # changed a probe constant cannot drift the committed fixture.
    for method, key, value in (
        ("display.install", "profile_key", _FIXED_INSTALL_PROFILE_KEY),
        ("spawn_tree.save", "path", _FIXED_SPAWN_PATH),
        ("vault.add", "id", _FIXED_VAULT_ID),
    ):
        payload = payloads.get(method)
        if isinstance(payload, dict):
            payload[key] = value
    # projects.create wraps the project under a `project` key.
    project = payloads.get("projects.create")
    if isinstance(project, dict) and isinstance(project.get("project"), dict):
        project["project"]["id"] = _FIXED_PROJECT_ID
    # tools.configure's enabled toolsets come from the host's plugin inventory;
    # pin them so the fixture is reproducible on any machine.
    configure = payloads.get("tools.configure")
    if isinstance(configure, dict):
        configure["enabled_toolsets"] = list(_FIXED_ENABLED_TOOLSETS)

    missing = set(IMPLEMENTED_METHODS) - set(payloads)
    if missing:
        raise RuntimeError(f"no golden payload for {sorted(missing)}")
    return {FIXTURE: _compact(payloads)}


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for name, text in build_fixtures().items():
        (OUT / name).write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {name} ({len(text)} bytes)")


if __name__ == "__main__":
    main()
