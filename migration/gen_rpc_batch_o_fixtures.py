"""Generate golden wire fixtures for the F6-RPC-O no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_o_fixtures.py

``migration/fixtures/contracts/rpc_batch_o.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_o_parity.py``
and the Rust byte-parity gate in ``rpc_batch_o_parity.rs``.

Every payload is the canonical clean-home / fail-open / no-op snapshot of a REAL
registered method, built against the pinned Python Pydantic ``Result`` model and
validated through ``Result.model_validate`` before it is dumped — never
hand-written JSON. Each snapshot selects the deterministic answer a fresh
profile produces when there is no live account, no stored project/foreign
session, no configured provider/OAuth flow, no pet and no host fact: a blocked
shell command, an absent provider credential, an unfillable login, an unknown
foreign session, no pet to adopt/export, an unconfigured OAuth flow, a logged-out
billing step-up, an unqueued handoff, a fresh onboarding start and a side-task
that never spawned. Every real-system read (session key, task id, run id,
foreign-session id, wall clock, host account) is pinned to a fixed, documented
clean-home value explicitly below, so the fixture is reproducible across sibling
generator imports. No install id, cwd, process epoch, live account, session or
host fact is invented; stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_o_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_o.json"

# No-op / fail-open catalog methods implemented in Rust (F6-RPC-O).
IMPLEMENTED_METHODS = (
    "billing.step_up",
    "model.disconnect",
    "vault.preview.fill",
    "session.foreign.preview",
    "session.foreign.import",
    "pet.select",
    "pet.export",
    "mcp.servers.oauth.start",
    "handoff.request",
    "onboarding.start",
    "prompt.btw",
    "shell.exec",
)

# Fixed, documented clean-home stamps for the few values a real handler would
# otherwise generate (session keys, task/run ids, foreign-session id). They are
# the F6-RPC-O equivalent of the `_FIXED_*` ids in `gen_rpc_batch_n_fixtures.py`.
_FIXED_SESSION_KEY = "fixed-probe-key"
_FIXED_FOREIGN_ID = "fixed-foreign-session"
_FIXED_ONBOARDING_SESSION = "fixed-onboarding-session"
_FIXED_ONBOARDING_KEY = "fixed-onboarding-key"
_FIXED_RUN_ID = "fixed-run-id"
_FIXED_TASK_ID = "fixed-btw-task"
_FIXED_PET_SLUG = "nonexistent-pet"

# The canonical fail-open / empty / no-op snapshot for each method. Key order
# matters only for readability: the wire shape comes from the Pydantic model's
# `model_dump_json(by_alias=True)` in `_wire` below.
_SNAPSHOTS: dict[str, dict] = {
    # Logged-out billing step-up: `_billing_call` resolves to an `ok` envelope,
    # never a JSON-RPC error, with `granted` downscoped to false.
    "billing.step_up": {
        "ok": False,
        "error": "not_authenticated",
        "message": "not authenticated",
        "granted": False,
    },
    # Unknown provider slug: no credentials to remove on a clean profile.
    "model.disconnect": {
        "slug": "probe-provider",
        "name": "Probe Provider",
        "disconnected": False,
    },
    # No saved login for the pinned browser handle: fill is a no-op.
    "vault.preview.fill": {
        "success": False,
        "error": "no saved login with this handle",
        "error_type": "not_found",
    },
    # No stored foreign session to preview or import on a clean home.
    "session.foreign.preview": {
        "messages": [],
        "total": 0,
        "truncated": False,
        "already_imported": None,
        "cwd": None,
    },
    "session.foreign.import": {
        "session_id": _FIXED_FOREIGN_ID,
        "already_imported": False,
    },
    # Pets disabled / not installed on a clean profile.
    "pet.select": {
        "ok": False,
        "slug": _FIXED_PET_SLUG,
        "displayName": None,
    },
    "pet.export": {
        "ok": False,
        "filename": "",
        "zipBase64": "",
    },
    # No configured OAuth server on a clean profile.
    "mcp.servers.oauth.start": {
        "ok": False,
        "session_id": "",
        "auth_url": "",
        "flow": "",
    },
    # No configured messaging platform / home channel on a clean gateway.
    "handoff.request": {
        "queued": False,
        "session_key": _FIXED_SESSION_KEY,
        "platform": "telegram",
        "home_name": "",
    },
    # A fresh onboarding start with no chat to resume (ids pinned explicitly).
    "onboarding.start": {
        "session_id": _FIXED_ONBOARDING_SESSION,
        "stored_session_id": _FIXED_ONBOARDING_KEY,
        "resumed": False,
        "run_id": _FIXED_RUN_ID,
    },
    # A side task that never spawned (id pinned explicitly).
    "prompt.btw": {"task_id": _FIXED_TASK_ID},
    # A blocked shell command on a clean profile: no output, non-zero exit.
    "shell.exec": {
        "stdout": "",
        "stderr": "command blocked",
        "code": 1,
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
