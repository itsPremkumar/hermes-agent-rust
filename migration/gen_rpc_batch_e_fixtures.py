"""Generate golden wire fixtures for the F6-RPC-E read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_e_fixtures.py

``migration/fixtures/contracts/rpc_batch_e.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_e_parity.py``
and the Rust byte-parity gate in ``rpc_batch_e_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below (clean-home / fail-open / empty-state inputs). Each raw handler
result is validated through its declared Pydantic ``Result`` model before it
is dumped, so the pinned bytes are exactly the model's canonical wire shape —
never hand-written JSON. Host-dependent lookups that the probe handlers touch
(room store, thumbnail framebuffer, wall-clock timestamp, inline-image mode)
are pinned to their documented clean-home snapshots so the fixture is
reproducible in a full pytest session as well as standalone. No live account,
install id, cwd, process epoch, session or host fact is invented.

``migration/test_rpc_batch_e_parity.py`` re-runs ``build_fixtures`` in memory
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
FIXTURE = "rpc_batch_e.json"

# Read-only catalog methods implemented in Rust (F6-RPC-E).
IMPLEMENTED_METHODS = (
    "billing.auto_reload",
    "billing.charge",
    "billing.keep_going_on_credits",
    "cron.manage",
    "display.thumbnail",
    "free_tier.ack_notice",
    "free_tier.claim_nudge",
    "groups.list",
    "image.render",
    "learning.delete",
    "learning.edit",
    "mcp.servers.status",
    "subscription.change",
    "subscription.preview",
    "subscription.upgrade",
)

# The canonical (clean-home / fail-open / empty) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    # 7 billing/subscription fields ride along as null on the fail-open result.
    "billing.auto_reload": {},  # no threshold/top_up_amount -> invalid_request fail-open
    "billing.charge": {},  # no amount_usd -> invalid_request fail-open
    "billing.keep_going_on_credits": {},  # no enabled bool -> invalid_request fail-open
    "subscription.change": {},  # no subscription_type_id/cancel -> invalid_request fail-open
    "subscription.preview": {},  # no subscription_type_id -> invalid_request fail-open
    "subscription.upgrade": {},  # no subscription_type_id -> invalid_request fail-open
    # Clean-home / zero-state reads.
    "cron.manage": {},  # no action -> list: zero jobs on a clean home
    "display.thumbnail": {},  # no display running -> data_url null
    "free_tier.ack_notice": {},  # no notice acknowledged on a clean home
    "free_tier.claim_nudge": {},  # no nudge claimed on a clean home
    "groups.list": {},  # no hosted rooms on a clean home
    "image.render": {},  # no path -> inline render mode off
    "learning.delete": {},  # empty slug -> skill-not-found fail-open
    "learning.edit": {},  # empty content -> fail-open
    "mcp.servers.status": {},  # no configured servers on a clean home
}

# Fixed clean-home timestamp (ms) for mcp.servers.status's `checked_at` field.
# The handler computes `int(time.time() * 1000)`; pinning the clock makes the
# otherwise host-dependent field deterministic.
_FIXED_TIME_MS = 1_700_000_000.0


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
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-e-"))
        import tui_gateway.server as server
        from unittest.mock import patch
        from contextlib import ExitStack

        # Pin the host-dependent lookups the probe handlers touch to their
        # documented clean-home snapshots. These mirror what a fresh install
        # with no display, no rooms and no configured servers returns; they
        # make the fixture reproducible when sibling generators have mutated
        # module-level state at import time.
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
