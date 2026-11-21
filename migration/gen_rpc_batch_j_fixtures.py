"""Generate golden wire fixtures for the F6-RPC-J read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_j_fixtures.py

``migration/fixtures/contracts/rpc_batch_j.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_j_parity.py``
and the Rust byte-parity gate in ``rpc_batch_j_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below. Each raw handler result is validated through its declared
Pydantic ``Result`` model before it is dumped, so the pinned bytes are exactly
the model's canonical wire shape — never hand-written JSON. Every probe selects
the deterministic clean-home / fail-open / no-op snapshot a clean profile
produces: a bare (blocked) CLI call, an empty event replay, no connector
accounts/connections, an unreadable battery (the documented fail-open), no
running display, no wake listener, no project facts for a clean cwd and the
public connector catalog. Host lookups the gateway touches — the connector
availability gate, the battery/voice/machine probes, room store, thumbnail
framebuffer, inline-image mode, wall clock and the test-isolation guard — are
pinned to fixed clean-home snapshots so the fixture is reproducible when sibling
generators have mutated module-level state at import time. A few unavoidable
stamps (the replay epoch, host-derived display/for_cwd paths and the wake input
device probe) are pinned explicitly *after* Pydantic validation, exactly as in
``gen_rpc_batch_g_fixtures.py``. No install id, cwd, process epoch, live account
or host fact is invented; stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_j_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_j.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-J).
IMPLEMENTED_METHODS = (
    "cli.exec",
    "session.events.since",
    "connectors.accounts",
    "connectors.catalog",
    "connectors.list",
    "system.battery",
    "display.status",
    "display.stop",
    "wake.status",
    "project.facts",
    "projects.for_cwd",
    "machine.facts",
)

# A deliberately absent identity: no session, op or profile can ever match it.
_ABSENT_ID = "__nonexistent__"

# A clean, empty working directory (created inside the probe's temp area) whose
# project facts / owning-project lookups are deterministic: no manifests, no
# git branch, no stored project.
_CLEAN_CWD_NAME = "hermes-rpc-j-clean-cwd"

# Fixed clean-home timestamp (ms) for host lookups that read the wall clock.
_FIXED_TIME_MS = 1_700_000_000.0

# Fixed replay epoch for `session.events.since` (normally a per-process random
# hex token). Pinned after validation so the wire is reproducible.
_FIXED_EPOCH = "00000000000000000000000000000000"

# Fixed clean-home display identity paths (normally derived from the active
# profile home). Pinned after validation.
_FIXED_PROFILE = "default"
_FIXED_PROFILE_KEY = "<clean-home>"

# Fixed clean cwd echoed by `projects.for_cwd` (normally the resolved temp
# probe directory). Pinned after validation so the fixture is host-independent.
_FIXED_CWD = "<clean-cwd>"

# Fixed host-probe snapshots for the patched lookups. These mirror a fresh
# install with no hosted rooms, no display, no inline-image terminal, no wake
# device, no battery and a generic machine — not a fabricated runtime fact.
_CLEAN_VOICE_REQUIREMENTS = {
    "available": False,
    "audio_available": False,
    "stt_available": False,
    "details": "",
}
_CLEAN_INPUT_DEVICE = {
    "selector": None,
    "name": None,
    "error": None,
    "max_input_channels": None,
    "default_samplerate": None,
    "hostapi_index": None,
    "hostapi": None,
}
_CLEAN_MACHINE_FACTS = {
    "machine": {
        "os_family": "win32",
        "os_release": "11",
        "native_arch": "amd64",
        "cpu_model": "Generic CPU",
        "ram_gb": 8,
        "gpu_class": "none",
        "vendor": "GenericVendor",
        "wsl": False,
        "container": False,
    },
    "machine_kind": "PC",
    "has_nvidia_gpu": False,
    "nvidia_platform": None,
    "locale": "en-US",
}


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


def _no_battery():
    """Make `system.battery` take its documented, deterministic fail-open path."""
    raise RuntimeError("no battery on this host")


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
        # handler resolves config/state under the clean profile. Force the test
        # isolation guard too so stateful reads answer the clean-home empty
        # result instead of a developer's production state.db.
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-j-"))
        clean_cwd = Path(tempfile.gettempdir()) / _CLEAN_CWD_NAME
        clean_cwd.mkdir(parents=True, exist_ok=True)

        import tui_gateway.server as server  # noqa: F401  (registers handlers)
        from unittest.mock import patch
        from contextlib import ExitStack

        # The canonical (clean-home / fail-open / no-op) probe params for each
        # method. The Rust handler ignores params and always serves the pinned
        # snapshot; these are the exact inputs whose real result is recorded.
        probe_params = {
            "cli.exec": {},  # bare `hermes` is interactive -> deterministic blocked hint
            "session.events.since": {"session_id": _ABSENT_ID, "last_seen": 0},  # empty replay
            "connectors.accounts": {},  # no hosted accounts on a clean profile
            "connectors.catalog": {},  # the static public connector catalog
            "connectors.list": {"owner": {"type": "account"}},  # no connected apps
            "system.battery": {},  # unreadable battery -> documented fail-open
            "display.status": {},  # no display running on a clean home
            "display.stop": {},  # nothing to stop -> no-op status snapshot
            "wake.status": {},  # no wake listener owned by this caller
            "project.facts": {"cwd": str(clean_cwd)},  # empty dir -> no code facts
            "projects.for_cwd": {"cwd": str(clean_cwd)},  # no project owns a clean dir
            "machine.facts": {},  # pinned clean-machine host probe
        }

        # Pin host-dependent lookups the gateway touches to their documented
        # clean-home snapshots. These mirror a fresh install with no hosted
        # rooms, no display, no inline-image terminal, no connectors session,
        # no wake device, no battery and a fixed clock; they make the fixture
        # reproducible when sibling generators have mutated module state.
        clean_patches = (
            patch.dict(os.environ, {"HERMES_TEST_ISOLATION": "1"}),
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            patch("time.time", lambda: _FIXED_TIME_MS),
            patch(
                "tools.voice_mode.check_voice_requirements",
                lambda: dict(_CLEAN_VOICE_REQUIREMENTS),
            ),
            # The connector availability gate is a clean-profile capability
            # probe; with it on, the real handlers answer empty/public snapshots.
            patch("tools.connectors.connectors_available", lambda *a, **k: True),
            # Force `system.battery` down its documented always-resolves fail-open path.
            patch("agent.battery.read_battery", _no_battery),
            # Pin the host-fact lookup to a fixed clean-machine snapshot.
            patch(
                "hermes_platform.host.summary.summary",
                lambda: dict(_CLEAN_MACHINE_FACTS),
            ),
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

    # Pin the unavoidable stamps explicitly AFTER validation. Other fixture
    # generators can leave `time.time` patched or seed a different process epoch
    # in a full pytest session, so the patches above alone are not sufficient.
    since = payloads.get("session.events.since")
    if isinstance(since, dict):
        since["epoch"] = _FIXED_EPOCH

    for method in ("display.status", "display.stop"):
        payload = payloads.get(method)
        if isinstance(payload, dict):
            payload["profile"] = _FIXED_PROFILE
            payload["profile_key"] = _FIXED_PROFILE_KEY
            lease = payload.get("lease")
            if isinstance(lease, dict):
                lease["since"] = _FIXED_TIME_MS

    status = payloads.get("wake.status")
    if isinstance(status, dict):
        status["input_device"] = dict(_CLEAN_INPUT_DEVICE)

    for_cwd = payloads.get("projects.for_cwd")
    if isinstance(for_cwd, dict):
        for_cwd["cwd"] = _FIXED_CWD
        for_cwd["branch"] = ""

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
