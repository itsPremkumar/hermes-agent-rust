"""Generate golden wire fixtures for the F6-RPC-U no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_u_fixtures.py

``migration/fixtures/contracts/rpc_batch_u.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_u_parity.py``
and the Rust byte-parity gate in ``rpc_batch_u_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered catalog method, built against the pinned Python Pydantic ``Result``
model and validated through ``Result.model_validate`` before it is dumped —
never hand-written JSON. The snapshots select the deterministic answer a fresh
profile produces with no stored project, hosted room, screen, connector
account, live session or profile: an inactive account row, an unsupported
display snapshot, a no-hosted-room invite, an empty profile-create receipt and
zeroed session resume/activate/branch snapshots. Every real-system read (session
id, connection id, profile, wall clock) is pinned to a fixed, documented
clean-home value explicitly below, so the fixture is reproducible across sibling
generator imports. No install id, cwd, process epoch, live account or host fact
is invented; stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_u_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_u.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-U),
# in catalog order.
IMPLEMENTED_METHODS = (
    "connectors.accounts.rename",
    "display.switchSandboxImage",
    "groups.peer.invite",
    "profiles.create",
    "session.activate",
    "session.branch",
    "session.branch_stored",
    "session.branch_whole",
    "session.resume",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (a session id, connection id, profile and wall clock).
_FIXED_SESSION_ID = "fixed-session-id"
_FIXED_CONNECTION_ID = "fixed-connection-id"
_FIXED_PROFILE = "default"
_FIXED_PROFILE_KEY = "<clean-home>"
_FIXED_TIME_MS = 1_700_000_000.0

# Shared clean-home nested snapshots. `SessionLiveInfo` and `ProfileMirrored`
# have all-default fields, so an empty dict validates to the full default row.
_EMPTY_INFO = {}
_EMPTY_LEASE = {
    "holder": "agent",
    "viewer_id": None,
    "viewer_hash": None,
    "since": _FIXED_TIME_MS,
    "epoch": 0,
    "reason": "",
}

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # No hosted account to rename on a clean profile: an inactive, empty row.
    "connectors.accounts.rename": {
        "connection_id": _FIXED_CONNECTION_ID,
        "connector": "",
        "status": "inactive",
        "label": "",
        "active": False,
        "created_at": "",
        "updated_at": "",
    },
    # No pending sandbox-image switch on a clean home: the unsupported display
    # snapshot with no pinned docker image.
    "display.switchSandboxImage": {
        "profile": _FIXED_PROFILE,
        "supported": False,
        "installed": False,
        "missing": [],
        "running": False,
        "geometry": "",
        "lease": dict(_EMPTY_LEASE),
        "profile_key": _FIXED_PROFILE_KEY,
        "docker_image": "",
    },
    # No hosted room link on a clean gateway: an empty catalog and an
    # unavailable endpoint.
    "groups.peer.invite": {
        "grant": "fixed-grant-id",
        "target_profile": _FIXED_PROFILE,
        "catalog": {
            "installation_id": _FIXED_PROFILE_KEY,
            "protocol_versions": [],
            "link_modes": [],
            "persistent_process": False,
            "text": False,
            "attachments": False,
            "execution_policy": {
                "version": 0,
                "target_profile": _FIXED_PROFILE,
                "enabled_toolsets": [],
                "approval_mode": "manual",
                "max_iterations": 0,
                "policy_digest": "",
            },
            "catalog_digest": "",
        },
        "endpoint": {"available": False, "reason": "no hosted room"},
    },
    # A clean profile-create receipt with nothing mirrored or set.
    "profiles.create": {"name": "", "path": "", "mirrored": {}},
    # No live resume target: the zeroed live-session snapshot.
    "session.resume": {
        "session_id": _FIXED_SESSION_ID,
        "message_count": 0,
        "messages": [],
        "info": dict(_EMPTY_INFO),
    },
    # No live session to attach to: the same zeroed snapshot.
    "session.activate": {
        "session_id": _FIXED_SESSION_ID,
        "message_count": 0,
        "messages": [],
        "info": dict(_EMPTY_INFO),
    },
    # No live session to branch: the zeroed branch snapshot; the transcript is
    # never echoed across the wire.
    "session.branch": {
        "session_id": _FIXED_SESSION_ID,
        "stored_session_id": "",
        "title": "",
        "parent": "",
        "message_count": 0,
        "messages": [],
        "info": dict(_EMPTY_INFO),
    },
    # No stored parent to branch: an empty whole-session branch with omitted
    # transcript.
    "session.branch_stored": {
        "session_id": _FIXED_SESSION_ID,
        "stored_session_id": "",
        "message_count": 0,
        "messages_omitted": True,
        "info": dict(_EMPTY_INFO),
    },
    # No live session to branch whole: an empty branch with omitted transcript.
    "session.branch_whole": {
        "session_id": _FIXED_SESSION_ID,
        "stored_session_id": "",
        "title": "",
        "parent": "",
        "message_count": 0,
        "messages_omitted": True,
        "info": dict(_EMPTY_INFO),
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
