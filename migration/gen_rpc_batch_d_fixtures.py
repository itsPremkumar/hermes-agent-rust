"""Generate golden wire fixtures for the F6-RPC-D read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_d_fixtures.py

``migration/fixtures/contracts/rpc_batch_d.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_d_parity.py``
and the Rust byte-parity gate in ``rpc_batch_d_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below (clean-home / fail-open / empty-state inputs). Each raw handler
result is validated through its declared Pydantic ``Result`` model before it
is dumped, so the pinned bytes are exactly the model's canonical wire shape —
never hand-written JSON. Only methods whose clean-home result is a deterministic
snapshot independent of the host's machine facts, live accounts, sessions,
install id or cwd are selected; stateful/host-dependent methods stay Python-only.

``migration/test_rpc_batch_d_parity.py`` re-runs ``build_fixtures`` in memory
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
FIXTURE = "rpc_batch_d.json"

# Read-only catalog methods implemented in Rust (F6-RPC-D).
IMPLEMENTED_METHODS = (
    "billing.charge_status",
    "complete.path",
    "complete.slash",
    "free_tier.status",
    "learning.detail",
    "learning.frames",
    "pet.cells",
    "pet.generate.status",
    "pet.info",
    "projects.list",
    "subagent.roster",
    "vault.sources",
)

# The canonical (clean-home / fail-open / empty) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    "billing.charge_status": {},  # no charge id -> invalid_charge_id fail-open
    "complete.path": {"query": ""},  # empty prefix -> no completions
    "complete.slash": {"query": ""},  # empty prefix -> no completions
    "free_tier.status": {},  # free tier disabled on a clean profile
    "learning.detail": {},  # no slug -> skill-not-found fail-open
    "learning.frames": {},  # no learning recorded on a clean home
    "pet.cells": {},  # pets disabled -> all-null cell result
    "pet.generate.status": {},  # reference-capable backend availability
    "pet.info": {},  # no active pet -> all-null info result
    "projects.list": {},  # clean profile has no projects
    "subagent.roster": {},  # no delegated children under a clean home
    "vault.sources": {},  # static source list + clean-home install state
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
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-d-"))
        import tui_gateway.server as server
        from unittest.mock import patch

        # pet.generate.status reads the live provider inventory, which other
        # fixture generators can mutate at import time. Pin the two lookups to
        # the clean-home snapshot so this fixture is reproducible in a full
        # pytest session as well as standalone.
        provider_patches = (
            patch(
                "agent.pet.generate.imagegen.resolve_provider",
                lambda *a, **k: object(),
            ),
            patch(
                "agent.pet.generate.imagegen.list_sprite_providers",
                lambda *a, **k: [{"name": "openrouter", "label": "OpenRouter", "default": True}],
            ),
        )

        from contextlib import ExitStack

        with ExitStack() as stack:
            for patcher in provider_patches:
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
