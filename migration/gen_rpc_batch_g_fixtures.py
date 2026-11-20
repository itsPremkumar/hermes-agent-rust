"""Generate golden wire fixtures for the F6-RPC-G read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_g_fixtures.py

``migration/fixtures/contracts/rpc_batch_g.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_g_parity.py``
and the Rust byte-parity gate in ``rpc_batch_g_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below (clean-home / fail-open / no-op inputs). Each raw handler result
is validated through its declared Pydantic ``Result`` model before it is
dumped, so the pinned bytes are exactly the model's canonical wire shape —
never hand-written JSON. Every probe selects the deterministic fail-open /
no-op snapshot a clean profile produces: no installed/generated pets, an empty
skill registry, no background processes to stop, no display lease to release,
no image backend, no browser connection, no wake listener and an MCP reload
that still requires confirmation. Host lookups the gateway touches at import
(room store, thumbnail framebuffer, inline-image mode, wall clock and the
skill registry) are pinned to their documented clean-home values so the
fixture is reproducible in a full pytest session as well as standalone. No
install id, cwd, process epoch, live account, session or host fact is invented;
stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_g_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_g.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-G).
IMPLEMENTED_METHODS = (
    "pet.thumb",
    "pet.gallery",
    "pet.cancel",
    "shared_metrics.startup_latency",
    "process.stop",
    "skills.reload",
    "display.lease.release",
    "plugins.manage",
    "image.generate",
    "browser.manage",
    "wake.start",
    "reload.mcp",
)

# The canonical (clean-home / fail-open / no-op) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    "pet.thumb": {"slug": "nonexistent-pet-slug"},  # missing pet -> fail-open thumbnail
    "pet.gallery": {"localOnly": True},  # local-only -> no remote manifest, empty gallery
    "pet.cancel": {},  # no in-flight generation token -> no-op
    "shared_metrics.startup_latency": {},  # metrics opted out -> recorded no-op
    "process.stop": {},  # no tracked child processes -> killed=0
    "skills.reload": {},  # clean home -> zero added/removed/unchanged skills
    "display.lease.release": {},  # no lease held -> default clean-home lease
    "plugins.manage": {"action": "auto_update"},  # read-only: no enable -> all-null snapshot
    "image.generate": {},  # no image backend configured -> fail-open
    "browser.manage": {"action": "status"},  # no CDP browser connected -> fail-open
    "wake.start": {},  # no STT configured -> unavailable fail-open
    "reload.mcp": {},  # no confirmation -> confirm_required guard, no reload
}

# Fixed clean-home timestamp (ms) for `display.lease.release`'s `since` field.
# The lease handler stamps `int(time.time())` when it publishes the default
# lease; pinning the clock keeps the otherwise host-dependent field deterministic.
_FIXED_TIME_MS = 1_700_000_000.0

# A fresh profile has no skills installed. `reload_skills()` scans the host's
# skills dirs and the in-process registry (which sibling generators may have
# mutated), so pin it to the documented clean-home result for reproducibility.
_CLEAN_SKILLS_RESULT = {
    "added": [],
    "removed": [],
    "unchanged": [],
    "total": 0,
    "commands": 0,
}


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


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
        # handler resolves config/state under the clean profile.
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-g-"))
        import tui_gateway.server as server
        from unittest.mock import patch
        from contextlib import ExitStack

        # Pin host-dependent lookups the gateway touches at import to their
        # documented clean-home snapshots. These mirror a fresh install with
        # no hosted rooms, no display, no inline-image terminal, no skills and
        # a fixed clock; they make the fixture reproducible when sibling
        # generators have mutated module-level state at import time.
        clean_patches = (
            patch(
                "gateway.hosted_rooms.list_rooms",
                lambda *a, **k: [],
            ),
            patch(
                "tools.bot_desktop.thumbnail.thumbnail_data_url",
                lambda *a, **k: None,
            ),
            patch(
                "agent.terminal_image.resolve_inline_mode",
                lambda *a, **k: "off",
            ),
            patch(
                "time.time",
                lambda: _FIXED_TIME_MS,
            ),
            patch(
                "agent.skill_commands.reload_skills",
                lambda *a, **k: dict(_CLEAN_SKILLS_RESULT),
            ),
        )

        with ExitStack() as stack:
            for patcher in clean_patches:
                stack.enter_context(patcher)
            for name in IMPLEMENTED_METHODS:
                handler = server._methods.get(name)
                if handler is None:
                    raise RuntimeError(f"{name} has no registered Python handler")
                response = handler(1, dict(PROBE_PARAMS[name]))
                if "error" in response:
                    raise RuntimeError(f"{name} probe returned an error: {response['error']}")
                result = METHODS[name].result
                payloads[name] = _wire(result.model_validate(response["result"]))
    finally:
        if token is not None:
            reset_hermes_home_override(token)

    # The lease's `since` is a wall-clock stamp. Pin it explicitly after
    # validation: other fixture generators can leave `time.time` patched in a
    # full pytest session, so the patch above alone is not always sufficient.
    lease_payload = payloads.get("display.lease.release")
    if isinstance(lease_payload, dict) and isinstance(lease_payload.get("lease"), dict):
        lease_payload["lease"]["since"] = _FIXED_TIME_MS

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
