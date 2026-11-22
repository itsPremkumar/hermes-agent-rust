"""Generate golden wire fixtures for the F6-RPC-P no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_p_fixtures.py

``migration/fixtures/contracts/rpc_batch_p.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_p_parity.py``
and the Rust byte-parity gate in ``rpc_batch_p_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered method, built against the pinned Python Pydantic ``Result`` model and
validated through ``Result.model_validate`` before it is dumped — never
hand-written JSON. Each snapshot selects the deterministic answer a fresh
profile produces when there is no live bot chat, no open connection operation,
no hosted room, no provider, no stored message/pet/session and no spawned side
agent: an empty relayed reply, a no-op connection answer/wake, zero cancelled
work, an unsettled approval/grant, an empty completion, no reaction rows, a
not-found pet rename, no preview/background agent and no session to delete.
Every real-system read (task ids, the session row id) is pinned to a fixed,
documented clean-home value explicitly below, so the fixture is reproducible
across sibling generator imports. No install id, cwd, process epoch, live
account, session or host fact is invented; stateful and host-dependent paths
stay Python-only.

``migration/test_rpc_batch_p_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_p.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-P), in catalog order.
IMPLEMENTED_METHODS = (
    "bot_relay.deliver",
    "connection.respond",
    "connectors.operation.wake",
    "groups.approve",
    "groups.peer.revoke",
    "groups.stop",
    "llm.oneshot",
    "message.react",
    "pet.rename",
    "preview.restart",
    "prompt.background",
    "session.delete",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (side/preview task ids and the stored session id). They are
# the F6-RPC-P equivalent of the `_FIXED_*` ids in `gen_rpc_batch_o_fixtures.py`.
_FIXED_BACKGROUND_TASK = "fixed-background-task"
_FIXED_PREVIEW_TASK = "fixed-preview-task"
_FIXED_SESSION_ID = "fixed-session-id"

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No Bot Chat to deliver into on a clean gateway: an empty one-turn reply.
    "bot_relay.deliver": {
        "reply": "",
    },
    # No open connection operation to answer: the no-op ok result, not settled.
    "connection.respond": {
        "status": "ok",
        "settled": False,
    },
    # The browser leg came back but no operation is open: no-op ok.
    "connectors.operation.wake": {
        "status": "ok",
    },
    # No pending room approval: nothing approved, empty answer.
    "groups.approve": {
        "approved": False,
        "result": {},
    },
    # No such target-issued room grant on a clean home: nothing revoked.
    "groups.peer.revoke": {
        "revoked": False,
    },
    # No queued or running hosted-room work: zero cancelled.
    "groups.stop": {
        "cancelled": 0,
    },
    # No provider configured on a clean profile: the empty completion.
    "llm.oneshot": {
        "text": "",
    },
    # No persisted row with this pinned id: no reactions to report.
    "message.react": {
        "row_id": 0,
        "reactions": [],
    },
    # No installed pet with this slug: nothing renamed.
    "pet.rename": {
        "ok": False,
        "slug": "nonexistent-pet",
        "displayName": None,
    },
    # No preview agent spawned: task id pinned explicitly.
    "preview.restart": {
        "task_id": _FIXED_PREVIEW_TASK,
    },
    # No background agent spawned: task id pinned explicitly.
    "prompt.background": {
        "task_id": _FIXED_BACKGROUND_TASK,
    },
    # No stored session with this pinned id: nothing deleted.
    "session.delete": {
        "deleted": _FIXED_SESSION_ID,
    },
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
