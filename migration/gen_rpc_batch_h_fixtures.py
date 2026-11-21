"""Generate golden wire fixtures for the F6-RPC-H read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_h_fixtures.py

``migration/fixtures/contracts/rpc_batch_h.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_h_parity.py``
and the Rust byte-parity gate in ``rpc_batch_h_parity.rs``.

Every payload is captured from the REAL registered Python handler, called
in-process against a fresh temporary Hermes home with the documented probe
params below (clean-home / fail-open / no-op inputs). Each raw handler result
is validated through its declared Pydantic ``Result`` model before it is
dumped, so the pinned bytes are exactly the model's canonical wire shape —
never hand-written JSON. Every probe selects the deterministic fail-open /
no-op snapshot a clean profile produces: a clean skill registry, no wake-word
owner, no open clarify/approval requests, no OAuth flows, a logged-out vault,
no installed pets and a read-only no-op for each mutation-shaped method. Host
lookups the gateway touches at import (room store, thumbnail framebuffer,
inline-image mode, wall clock, skill list, wake detector and the background
TTS thread) are pinned to their documented clean-home values so the fixture is
reproducible when sibling generators have mutated module-level state at import
time. No install id, cwd, process epoch, live account, session or host fact is
invented; stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_h_parity.py`` re-runs ``build_fixtures`` in memory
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
FIXTURE = "rpc_batch_h.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-H).
IMPLEMENTED_METHODS = (
    "pet.disable",
    "vault.lock",
    "delegation.pause",
    "voice.tts",
    "wake.feed",
    "request.answer",
    "clarify.lock",
    "mcp.servers.oauth.poll",
    "mcp.servers.oauth.cancel",
    "mcp.servers.oauth.callback",
    "skills.manage",
    "pet.scale",
    "vault.source.set",
    "vault.remove",
    "bot_relay.reply",
)

# A deliberately absent identity: no open clarification/approval request and no
# OAuth flow can ever match it, so those probes deterministically fail open.
_ABSENT_ID = "__nonexistent__"

# The canonical (clean-home / fail-open / no-op) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    "pet.disable": {},  # no active pet -> turning the display off is a no-op
    "vault.lock": {},  # no unlocked manager on a clean home -> locked=True
    "delegation.pause": {"paused": True},  # explicit pause always returns the new state, True
    "voice.tts": {"text": "hello"},  # speak request is accepted -> status=speaking
    "wake.feed": {"pcm": "AAAA"},  # no wake listener owned by this caller -> not_owner
    "request.answer": {"id": _ABSENT_ID, "result": {}},  # no such open request -> expired
    "clarify.lock": {"request_id": _ABSENT_ID, "question_id": "q"},  # expired
    "mcp.servers.oauth.poll": {"name": _ABSENT_ID, "session_id": _ABSENT_ID},  # no flow -> fail-open
    "mcp.servers.oauth.cancel": {"name": _ABSENT_ID, "session_id": _ABSENT_ID},  # no flow -> fail-open
    "mcp.servers.oauth.callback": {  # no flow -> fail-open
        "name": _ABSENT_ID,
        "session_id": _ABSENT_ID,
        "code": "",
        "state": "",
    },
    "skills.manage": {"action": "list"},  # clean home -> empty skill registry
    "pet.scale": {"scale": 1.0},  # persist a valid scale -> ok=True, scale echoed
    "vault.source.set": {"name": "bitwarden", "enabled": False},  # disable a known source
    "vault.remove": {"id": _ABSENT_ID},  # no such vault item -> removed=False
    "bot_relay.reply": {"id": "0" * 32},  # well-formed envelope id -> reply written, ok=True
}

# Fixed clean-home timestamp (ms) for host lookups that would otherwise read the
# clock (the bot-relay reply file's internal stamp, not its returned wire).
_FIXED_TIME_MS = 1_700_000_000.0

# A fresh profile has no skills installed. Pin the skill list/wake detector so
# the fixture is reproducible when sibling generators left module-level state.
_CLEAN_SKILLS_RESULT = {
    "added": [],
    "removed": [],
    "unchanged": [],
    "total": 0,
    "commands": 0,
}


class _NoopThread:
    """Stands in for a spawned TTS thread so the generator stays hermetic."""

    def start(self) -> None:
        return None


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
        token = set_hermes_home_override(tempfile.mkdtemp(prefix="hermes-rpc-h-"))
        import tui_gateway.server as server
        from unittest.mock import patch
        from contextlib import ExitStack

        # Pin host-dependent lookups the gateway touches at import to their
        # documented clean-home snapshots. These mirror a fresh install with
        # no hosted rooms, no display, no inline-image terminal, no skills, no
        # wake listener, no TTS thread and a fixed clock; they make the fixture
        # reproducible when sibling generators have mutated module-level state.
        clean_patches = (
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            patch("time.time", lambda: _FIXED_TIME_MS),
            patch(
                "agent.skill_commands.reload_skills",
                lambda *a, **k: dict(_CLEAN_SKILLS_RESULT),
            ),
            patch("hermes_cli.banner.get_available_skills", lambda *a, **k: {}),
            patch("tools.wake_word.feed_audio", lambda *a, **k: False),
            patch("agent.memory_provider.spawn_context_thread", lambda *a, **k: _NoopThread()),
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
