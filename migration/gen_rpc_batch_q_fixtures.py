"""Generate golden wire fixtures for the F6-RPC-Q no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_q_fixtures.py

``migration/fixtures/contracts/rpc_batch_q.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_q_parity.py``
and the Rust byte-parity gate in ``rpc_batch_q_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered method, built against the pinned Python Pydantic ``Result`` model and
validated through ``Result.model_validate`` before it is dumped — never
hand-written JSON. Each snapshot selects the deterministic answer a fresh
profile produces when there is no open connector operation or account, no
attached image, no pending turn or compression, no checkpoint to restore, no
stored project and no spawned side command: a settled-empty operation status,
an idempotent account removal, an unattached image, a no-op submit/compress, a
failed restore, empty project stores and an all-null slash execution. Every
real-system read (the operation id, connection id, connector name and the
operation deadline) is pinned to a fixed, documented clean-home value
explicitly below, so the fixture is reproducible across sibling generator
imports. No install id, cwd, process epoch, live account, session or host fact
is invented; stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_q_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_q.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-Q), in catalog order.
IMPLEMENTED_METHODS = (
    "connectors.accounts.remove",
    "connectors.operation.status",
    "image.attach",
    "image.attach_bytes",
    "pet.generate",
    "projects.archive",
    "projects.delete",
    "prompt.submit",
    "rollback.restore",
    "session.compress",
    "session.save",
    "slash.exec",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (a connector operation id / connection id / connector name
# and an operation deadline). They are the F6-RPC-Q equivalent of the
# `_FIXED_*` ids in `gen_rpc_batch_p_fixtures.py`.
_FIXED_OP_ID = "fixed-op-id"
_FIXED_CONNECTION_ID = "fixed-connection-id"
_FIXED_CONNECTOR = "fixed-connector"
_FIXED_DEADLINE_AT = 0.0

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No such account on a clean profile: the idempotent removed snapshot.
    "connectors.accounts.remove": {
        "connection_id": _FIXED_CONNECTION_ID,
        "connector": _FIXED_CONNECTOR,
        "status": "removed",
    },
    # No open connection operation on a clean profile: unsettled, no targets.
    "connectors.operation.status": {
        "op_id": _FIXED_OP_ID,
        "seq": 0,
        "deadline_at": _FIXED_DEADLINE_AT,
        "settled": False,
        "settled_at": None,
        "settled_by": None,
        "targets": [],
    },
    # No attached image: the fail-open result with an all-null image.
    "image.attach": {
        "attached": False,
    },
    # No attached image bytes: the same fail-open result.
    "image.attach_bytes": {
        "attached": False,
    },
    # No generation backend on a clean profile: no drafts, empty token.
    "pet.generate": {
        "ok": False,
        "token": "",
        "drafts": [],
    },
    # A clean profile has no projects to archive: empty store, no active id.
    "projects.archive": {
        "projects": [],
        "active_id": None,
    },
    # A clean profile has no projects to delete: empty store, no active id.
    "projects.delete": {
        "projects": [],
        "active_id": None,
    },
    # No turn admitted on a clean session: the all-null submit snapshot.
    "prompt.submit": {},
    # No checkpoint to restore: a failed, empty restore snapshot.
    "rollback.restore": {
        "success": False,
    },
    # No live session to compress: the all-null compression snapshot.
    "session.compress": {},
    # No stored session to save: no file written.
    "session.save": {},
    # No slash command run: the all-null execution snapshot.
    "slash.exec": {},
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
