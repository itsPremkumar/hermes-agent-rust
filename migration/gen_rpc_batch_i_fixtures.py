"""Generate golden wire fixtures for the F6-RPC-I read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_i_fixtures.py

``migration/fixtures/contracts/rpc_batch_i.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_i_parity.py``
and the Rust byte-parity gate in ``rpc_batch_i_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below (clean-home / fail-open / no-op inputs). Each raw handler result
is validated through its declared Pydantic ``Result`` model before it is
dumped, so the pinned bytes are exactly the model's canonical wire shape —
never hand-written JSON. Every probe selects the deterministic fail-open /
no-op snapshot a clean profile produces: no live session, no configured
projects, no installed pet, an absent setup profile and metrics/voice state
at their clean-home defaults. Host lookups the gateway touches (room store,
thumbnail framebuffer, inline-image mode, wall clock, the voice-status
requirement probe and the foreign-session browser) are pinned to fixed
clean-home values so the fixture is reproducible when sibling generators have
mutated module-level state at import time. ``HERMES_TEST_ISOLATION`` is forced
on for the probe so the session-store live-system guard answers the clean-home
empty result instead of reading a developer's production ``state.db``. No
install id, cwd, process epoch, live account or host fact is invented;
stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_i_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_i.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-I).
IMPLEMENTED_METHODS = (
    "session.close",
    "shared_metrics.set",
    "pet.remove",
    "setup.status",
    "setup.runtime_check",
    "projects.set_active",
    "projects.discover_repos",
    "projects.tree",
    "projects.record_repos",
    "projects.project_sessions",
    "voice.toggle",
    "session.foreign.list",
)

# A deliberately absent identity: no session, profile, project or pet can ever
# match it, so those probes deterministically fail open.
_ABSENT_ID = "__nonexistent__"

# The canonical (clean-home / fail-open / no-op) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    "session.close": {"session_id": _ABSENT_ID},  # no such live session -> not closed
    "shared_metrics.set": {"enabled": False, "send": False},  # clean home opts out, no re-ask
    "pet.remove": {"slug": _ABSENT_ID},  # no such pet -> ok=False, null displayName
    "setup.status": {"profile": _ABSENT_ID},  # unknown profile -> fail-open, no live probe
    "setup.runtime_check": {"profile": _ABSENT_ID},  # unknown profile -> fail-open
    "projects.set_active": {},  # clean home has no active project
    "projects.discover_repos": {},  # no repos stored on a clean home
    "projects.tree": {},  # no projects stored on a clean home
    "projects.record_repos": {},  # nothing to record on a clean home
    "projects.project_sessions": {"project_id": _ABSENT_ID},  # no such project -> null
    "voice.toggle": {"action": "status"},  # read-only voice status, clean-home default
    "session.foreign.list": {},  # no foreign sessions on a clean home
}

# Fixed clean-home timestamp (ms) for host lookups that would otherwise read the
# clock (not surfaced in any pinned wire for this batch — pinned for parity with
# the sibling generators' import-time patches).
_FIXED_TIME_MS = 1_700_000_000.0

# Pinned clean-home voice-status snapshot. The real handler is still called and
# its result validated; these only replace the host-dependent requirement probe
# and status builder so the wire is reproducible on any machine.
_CLEAN_VOICE_STATUS = {
    "enabled": False,
    "record_key": "ctrl+b",
    "tts": False,
    "stop_hint": None,
}
_CLEAN_VOICE_REQUIREMENTS = {
    "available": False,
    "audio_available": False,
    "stt_available": False,
    "details": "",
}

# A fresh profile has no foreign (Claude Code / Codex) sessions.
_CLEAN_FOREIGN_LIST = {
    "sessions": [],
    "next_offset": None,
    "host": "hermes",
    "unreadable": 0,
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
        # handler resolves config/state under the clean profile. Force the test
        # isolation guard too so stateful reads answer the clean-home empty
        # result instead of a developer's production state.db.
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-i-"))
        import tui_gateway.server as server
        from unittest.mock import patch
        from contextlib import ExitStack

        # Pin host-dependent lookups the gateway touches to their documented
        # clean-home snapshots. These mirror a fresh install with no hosted
        # rooms, no display, no inline-image terminal, no voice requirement,
        # no foreign sessions and a fixed clock; they make the fixture
        # reproducible when sibling generators have mutated module-level state.
        clean_patches = (
            patch.dict(os.environ, {"HERMES_TEST_ISOLATION": "1"}),
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            patch("time.time", lambda: _FIXED_TIME_MS),
            patch(
                "tui_gateway.methods_voice._voice_status_payload",
                lambda **k: dict(_CLEAN_VOICE_STATUS),
            ),
            patch(
                "tools.voice_mode.check_voice_requirements",
                lambda: dict(_CLEAN_VOICE_REQUIREMENTS),
            ),
            patch(
                "hermes_cli.foreign_sessions_browser.list_foreign_sessions",
                lambda *a, **k: dict(_CLEAN_FOREIGN_LIST),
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

    # None of this batch's pinned wires carry a wall-clock / process stamp: the
    # stateful snapshots are empty and the voice/foreign probes are pinned above.
    # The sibling generators pin their unavoidable stamps after validation;
    # there is no such field here, so no post-validation stamp pin is needed.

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
