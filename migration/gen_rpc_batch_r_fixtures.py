"""Generate golden wire fixtures for the F6-RPC-R read-only / no-op handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_r_fixtures.py

``migration/fixtures/contracts/rpc_batch_r.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_r_parity.py``
and the Rust byte-parity gate in ``rpc_batch_r_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered catalog method, built against the pinned Python Pydantic ``Result``
model and validated through ``Result.model_validate`` before it is dumped —
never hand-written JSON. The snapshots select the deterministic answer a fresh
profile produces with no attached file/PDF, no hosted room or attachment, no
connector policy layers or tool cache, and no live session to correct: an
unattached file/PDF, a missing-room/attachment fail-open, a deny-all policy with
no layers, an empty connector tool cache and a rejected correction with no live
session. Every real-system read (room id, gateway id, event id, actor id and
attachment id) is pinned to a fixed, documented clean-home value explicitly
below, so the fixture is reproducible across sibling generator imports. No
install id, cwd, process epoch, live account or host fact is invented; stateful
and host-dependent paths stay Python-only.

``migration/test_rpc_batch_r_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_r.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-R),
# in catalog order.
IMPLEMENTED_METHODS = (
    "connectors.policy.get",
    "connectors.tools",
    "file.attach",
    "groups.attachment.download",
    "groups.attachment.upload",
    "groups.context",
    "groups.log",
    "groups.replica_state",
    "groups.state",
    "pdf.attach",
    "session.redirect",
    "session.steer",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (a room id, gateway id, event id, actor id, attachment id
# and connector name). They are the F6-RPC-R equivalent of the `_FIXED_*` ids
# in `gen_rpc_batch_q_fixtures.py`.
_FIXED_ROOM_ID = "fixed-room-id"
_FIXED_GATEWAY_ID = "fixed-gateway-id"
_FIXED_EVENT_ID = "fixed-event-id"
_FIXED_ACTOR_ID = "fixed-actor-id"
_FIXED_ATTACHMENT_ID = "fixed-attachment-id"
_FIXED_CONNECTOR = "fixed-connector"

# Shared clean-home nested snapshots.
_EMPTY_AUTHORITY = {"gateway_id": _FIXED_GATEWAY_ID, "epoch": 0}
_EMPTY_ROOM_EVENT = {
    "room_id": _FIXED_ROOM_ID,
    "seq": 0,
    "event_id": _FIXED_EVENT_ID,
    "kind": "message",
    "actor": {"kind": "user", "id": _FIXED_ACTOR_ID},
    "payload": {},
    "created_at": 0.0,
}
_EMPTY_ATTACHMENT = {
    "attachment_id": _FIXED_ATTACHMENT_ID,
    "kind": "file",
    "name": "",
    "size": 0,
    "mime": "",
    "sha256": "",
    "state": "missing",
    "created_at": 0.0,
    "idempotent": False,
    "event_id": None,
}

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No layers on a clean profile: the documented deny-all fail-closed policy.
    "connectors.policy.get": {
        "layers": [],
        "effective": {
            "version": 1,
            "revision": "0",
            "issued_at_ms": 0,
            "mode": "deny-all",
        },
    },
    # No connector tool cache on a clean profile: an empty, stale tool catalog.
    "connectors.tools": {
        "connector": _FIXED_CONNECTOR,
        "toolkit_version": "",
        "etag": "",
        "fetched_at": 0.0,
        "source": "cache",
        "stale": True,
        "tools": [],
    },
    # No attached file: the all-empty fail-open result.
    "file.attach": {
        "attached": False,
        "name": "",
        "path": "",
        "ref_path": "",
        "ref_text": "",
        "uploaded": False,
    },
    # No such attachment on a clean gateway: a missing, byte-empty download.
    "groups.attachment.download": dict(_EMPTY_ATTACHMENT, data_base64=""),
    # An upload of an absent attachment: no-op, state=missing, no bytes stored.
    "groups.attachment.upload": dict(_EMPTY_ATTACHMENT),
    # No stored room context/event on a clean gateway: empty purpose/notes and a
    # pinned zero-seq event.
    "groups.context": {
        "context": {
            "purpose": "",
            "notes": "",
            "routing": "everyone",
            "lead_member_id": "",
        },
        "event": dict(_EMPTY_ROOM_EVENT),
    },
    # No room events on a clean gateway: an empty replay with zero counters.
    "groups.log": {
        "events": [],
        "cursor": 0,
        "latest_seq": 0,
        "has_more": False,
        "authority": dict(_EMPTY_AUTHORITY),
    },
    # No such replica on a clean gateway: an empty roster with zero seq/bytes.
    "groups.replica_state": {
        "room_id": _FIXED_ROOM_ID,
        "name": "",
        "members": [],
        "authority": dict(_EMPTY_AUTHORITY),
        "last_seq": 0,
        "latest_seq": 0,
        "event_bytes": 0,
        "created_at": 0.0,
        "updated_at": 0.0,
    },
    # No such room on a clean gateway: an empty, unknown-status room snapshot.
    "groups.state": {
        "room": {
            "room_id": _FIXED_ROOM_ID,
            "name": "",
            "members": [],
            "authority_gateway_id": _FIXED_GATEWAY_ID,
            "authority_epoch": 0,
            "revision": 0,
            "created_at": 0.0,
            "updated_at": 0.0,
        },
        "driver_status": None,
        "context": None,
        "change_events": None,
    },
    # No attached PDF: the all-empty fail-open result.
    "pdf.attach": {
        "attached": False,
        "filename": "",
        "pages_attached": 0,
        "pages": [],
        "count": 0,
        "text": "",
    },
    # No live session to redirect/steer: the rejected fail-open correction.
    "session.redirect": {"status": "rejected", "text": ""},
    "session.steer": {"status": "rejected", "text": ""},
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
