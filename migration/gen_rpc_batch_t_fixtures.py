"""Generate golden wire fixtures for the F6-RPC-T no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_t_fixtures.py

``migration/fixtures/contracts/rpc_batch_t.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_t_parity.py``
and the Rust byte-parity gate in ``rpc_batch_t_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered catalog method, built against the pinned Python Pydantic ``Result``
model and validated through ``Result.model_validate`` before it is dumped —
never hand-written JSON. The snapshots select the deterministic answer a fresh
profile produces with no stored project, configured model key, hosted room,
room event, room authority or session state: an all-default config snapshot, an
empty project row, an empty provider row, an empty room/event row and a zeroed
session create. Every real-system read (room id, gateway id, session id) is
pinned to a fixed, documented clean-home value explicitly below, so the fixture
is reproducible across sibling generator imports. No install id, cwd, process
epoch, live account or host fact is invented; stateful and host-dependent paths
stay Python-only.

``migration/test_rpc_batch_t_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_t.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-T),
# in catalog order.
IMPLEMENTED_METHODS = (
    "groups.continue",
    "groups.create",
    "groups.rename",
    "groups.send",
    "model.save_key",
    "projects.add_folder",
    "projects.get",
    "projects.remove_folder",
    "projects.set_primary",
    "projects.update",
    "session.create",
    "session.cwd.set",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (a room id, gateway id and session id). They are the
# F6-RPC-T equivalent of the `_FIXED_*` ids in `gen_rpc_batch_s_fixtures.py`.
_FIXED_ROOM_ID = "fixed-room-id"
_FIXED_GATEWAY_ID = "fixed-gateway-id"
_FIXED_SESSION_ID = "fixed-session-id"

# Shared clean-home nested snapshots.
_EMPTY_PROJECT = {"id": "", "slug": "", "name": "", "created_at": 0}
_EMPTY_ROOM = {
    "room_id": _FIXED_ROOM_ID,
    "name": "",
    "members": [],
    "authority_gateway_id": _FIXED_GATEWAY_ID,
    "authority_epoch": 0,
    "revision": 0,
    "created_at": 0.0,
    "updated_at": 0.0,
}
_EMPTY_EVENT = {
    "room_id": _FIXED_ROOM_ID,
    "seq": 0,
    "event_id": "",
    "kind": "",
    "actor": {"kind": "", "id": ""},
    "payload": {},
    "created_at": 0.0,
}

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No hosted room to continue: not continued, empty event row.
    "groups.continue": {"continued": False, "event": dict(_EMPTY_EVENT)},
    # No room to create on a clean gateway: the empty room row.
    "groups.create": {"room": dict(_EMPTY_ROOM)},
    # No room to rename: the empty room row.
    "groups.rename": {"room": dict(_EMPTY_ROOM)},
    # No hosted room to send into: not accepted, no driver started.
    "groups.send": {
        "event": dict(_EMPTY_EVENT),
        "client_event_id": None,
        "accepted": False,
        "driver_started": False,
    },
    # No saved model key: the empty provider row.
    "model.save_key": {"provider": {"slug": "", "name": ""}},
    # No stored project to add a folder to: the empty project row.
    "projects.add_folder": {"project": dict(_EMPTY_PROJECT)},
    # No stored project on a clean home: the empty project row.
    "projects.get": {"project": dict(_EMPTY_PROJECT)},
    # No stored project to remove a folder from: the empty project row.
    "projects.remove_folder": {"project": dict(_EMPTY_PROJECT)},
    # No stored project to make primary: the empty project row.
    "projects.set_primary": {"project": dict(_EMPTY_PROJECT)},
    # No stored project to update: the empty project row.
    "projects.update": {"project": dict(_EMPTY_PROJECT)},
    # No live session to create: the zeroed session-create snapshot.
    "session.create": {
        "session_id": _FIXED_SESSION_ID,
        "stored_session_id": "",
        "message_count": 0,
        "messages": [],
        "info": {},
    },
    # No live session cwd to read: the all-default config snapshot.
    "session.cwd.set": {},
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
