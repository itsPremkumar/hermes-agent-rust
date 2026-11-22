"""Generate golden wire fixtures for the F6-RPC-S no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_s_fixtures.py

``migration/fixtures/contracts/rpc_batch_s.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_s_parity.py``
and the Rust byte-parity gate in ``rpc_batch_s_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered catalog method, built against the pinned Python Pydantic ``Result``
model and validated through ``Result.model_validate`` before it is dumped —
never hand-written JSON. The snapshots select the deterministic answer a fresh
profile produces with no hosted room/task, no configured provider or connector
account, no profile to reconfigure, no hatchable pet, no session workspace and
no room authority to change: empty/scalar fail-open receipts, a deny-all policy,
an all-null configure/hatch snapshot and an empty settled connect operation.
Every real-system read (room id, gateway id, task/thread/turn id, operation id,
revision) is pinned to a fixed, documented clean-home value explicitly below,
so the fixture is reproducible across sibling generator imports. No install id,
cwd, process epoch, live account or host fact is invented; stateful and
host-dependent paths stay Python-only.

``migration/test_rpc_batch_s_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_s.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-S),
# in catalog order.
IMPLEMENTED_METHODS = (
    "connectors.connect",
    "connectors.policy.set",
    "groups.demote",
    "groups.disband",
    "groups.discard",
    "groups.peer.register",
    "groups.promote",
    "groups.replicate",
    "groups.retry",
    "pet.hatch",
    "profiles.configure",
    "session.workspace.move",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (a room id, gateway id, task/thread/turn id, operation id
# and policy revision). They are the F6-RPC-S equivalent of the `_FIXED_*` ids
# in `gen_rpc_batch_r_fixtures.py`.
_FIXED_ROOM_ID = "fixed-room-id"
_FIXED_GATEWAY_ID = "fixed-gateway-id"
_FIXED_TASK_ID = "fixed-task-id"
_FIXED_THREAD_ID = "fixed-thread-id"
_FIXED_TURN_ID = "fixed-turn-id"
_FIXED_OP_ID = "fixed-op-id"
_FIXED_REVISION = "0"

# Shared clean-home nested snapshots.
_EMPTY_AUTHORITY = {"gateway_id": _FIXED_GATEWAY_ID, "epoch": 0}
_EMPTY_TASK = {
    "room_id": _FIXED_ROOM_ID,
    "task_id": _FIXED_TASK_ID,
    "thread_id": _FIXED_THREAD_ID,
    "turn_id": _FIXED_TURN_ID,
    "status": "",
    "execution_generation": 0,
    "cancel_generation": 0,
}

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No hosted connector on a clean gateway: a settled operation with no targets.
    "connectors.connect": {
        "op_id": _FIXED_OP_ID,
        "seq": 0,
        "deadline_at": 0.0,
        "settled": True,
        "settled_at": 0.0,
        "targets": [],
    },
    # Setting no policy layers on a clean profile: the deny-all fail-closed policy.
    "connectors.policy.set": {
        "revision": _FIXED_REVISION,
        "effective": {
            "version": 1,
            "revision": _FIXED_REVISION,
            "issued_at_ms": 0,
            "mode": "deny-all",
        },
    },
    # No such room to demote: a fail-open authority snapshot.
    "groups.demote": {
        "room_id": _FIXED_ROOM_ID,
        "authority_gateway_id": _FIXED_GATEWAY_ID,
        "authority_epoch": 0,
        "idempotent": False,
    },
    # No such room to disband: an empty tombstone.
    "groups.disband": {
        "tombstone": {
            "room_id": _FIXED_ROOM_ID,
            "disbanded_at": 0.0,
            "idempotent": False,
        },
    },
    # No task to discard: nothing discarded, empty receipt.
    "groups.discard": {"discarded": False, "task": dict(_EMPTY_TASK)},
    # No peer to register on a clean gateway: fail-open registration.
    "groups.peer.register": {
        "registered": False,
        "mode": "",
        "transport_security": "",
        "target_install_id": "",
        "target_profile": "",
    },
    # No such room to promote: a fail-open authority snapshot.
    "groups.promote": {
        "room_id": _FIXED_ROOM_ID,
        "authority_gateway_id": _FIXED_GATEWAY_ID,
        "authority_epoch": 0,
        "previous_gateway_id": "",
        "previous_epoch": 0,
        "claim_seq": 0,
        "latest_seq": 0,
    },
    # No such room to replicate: an empty roster with zero seq/bytes.
    "groups.replicate": {
        "room_id": _FIXED_ROOM_ID,
        "stored_seq": 0,
        "ingested": 0,
        "authority": dict(_EMPTY_AUTHORITY),
        "caught_up": False,
    },
    # No task to retry: nothing retried, empty receipt.
    "groups.retry": {"retried": False, "task": dict(_EMPTY_TASK)},
    # No pet in the petdex manifest: hatch is a no-op with an all-null sprite.
    "pet.hatch": {
        "ok": False,
        "slug": "",
        "displayName": "",
        "warnings": [],
        "pet": {},
    },
    # No profile settings to apply: nothing applied.
    "profiles.configure": {"ok": False, "applied": {}},
    # No live session workspace to move: the empty-cwd fail-open snapshot.
    "session.workspace.move": {"cwd": ""},
}


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


def build_fixtures() -> dict[str, str]:
    """Return {filename: exact file text} without touching the filesystem."""
    from tui_gateway.contracts.registry import METHODS

    for name in IMPLEMENTED_METHODS:
        if name not in METHODS:
            raise RuntimeError(f"{name} is not in the pinned method catalog")
        if name not in _SNAPSHOTS:
            raise RuntimeError(f"{name} has no clean-home snapshot")

    payloads: dict[str, dict] = {}
    for name in IMPLEMENTED_METHODS:
        result = METHODS[name].result
        payloads[name] = _wire(result.model_validate(dict(_SNAPSHOTS[name])))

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
