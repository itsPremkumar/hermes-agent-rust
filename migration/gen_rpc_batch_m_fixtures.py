"""Generate golden wire fixtures for the F6-RPC-M read-only / no-op / fail-open handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_m_fixtures.py

``migration/fixtures/contracts/rpc_batch_m.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_m_parity.py``
and the Rust byte-parity gate in ``rpc_batch_m_parity.rs``.

Every payload is captured from the REAL registered Python handler, called in
process against a fresh temporary Hermes home with the documented probe params
below. Each raw handler result is validated through its declared Pydantic
``Result`` model before it is dumped, so the pinned bytes are exactly the
model's canonical wire shape — never hand-written JSON. Every probe selects a
deterministic clean-home / fail-open / no-op snapshot: an empty live session
(no pending handoff, no transcript rows, no reactions, no active goal/loop/
heartbeat, no clipboard image and no approvals to settle), so each mutation-
shaped method reports the canonical "nothing happened" result. Host lookups the
gateway touches — the hosted-room store, thumbnail framebuffer, inline-image
mode, wall clock, the live-session registry/steering authority and the launch
profile's state store — are pinned to documented clean-home snapshots so the
fixture is reproducible across sibling generator imports. No install id, cwd,
process epoch, live account or host fact is invented; the few unavoidable echo
stamps (session key, title, resize width, clipboard message) are pinned
explicitly *after* validation, exactly as in ``gen_rpc_batch_g_fixtures.py``.
Stateful and host-dependent paths stay Python-only.

``migration/test_rpc_batch_m_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
from contextlib import ExitStack, contextmanager
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_m.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-M).
IMPLEMENTED_METHODS = (
    "handoff.fail",
    "image.detach",
    "session.undo",
    "session.title",
    "session.interrupt",
    "terminal.resize",
    "approval.received",
    "session.set_hidden",
    "clipboard.paste",
    "approval.respond",
    "session.archive",
    "session.control",
)

# One fixed, empty live-session id/key and fixed echo values: no handoff,
# approval, goal or clipboard fact can ever match them.
_FIXED_SESSION_ID = "fixed-probe-session"
_FIXED_SESSION_KEY = "fixed-probe-key"
_FIXED_TITLE = "probe-title"
_FIXED_COLS = 80
_FIXED_GOAL_ACTION = "goal.clear"
_ABSENT_ID = "__absent__"
_CLIPBOARD_MESSAGE = "No image found in clipboard"

# Fixed clean-home timestamp (ms) for host lookups that read the wall clock.
_FIXED_TIME_MS = 1_700_000_000.0


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


@contextmanager
def _clean_db(home: Path):
    """A real, empty persistence store rooted at the probe's clean home.

    Stateful reads resolve the launch profile's store by default; under the
    host's live-system guard that points at a production ``state.db``. Binding
    them to a fresh on-disk store under the temp home makes the snapshot both
    real and deterministic.
    """
    from persistence_assembly import open_persistence, profile_scope

    db = open_persistence(profile_scope(home=home), eager=True)
    try:
        yield db
    finally:
        try:
            db.close()
        except Exception:  # health: allow BLE001 -- best-effort close of a temp store
            pass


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
        # handler resolves config/state under the clean profile. Force the
        # test isolation guard too so stateful reads never reach a production
        # store.
        clean_home = Path(tempfile.mkdtemp(prefix="hermes-rpc-m-"))
        token = set_hermes_home_override(clean_home)
        import tui_gateway.server as server

        # The canonical probe params. The Rust handler ignores params and
        # always serves the pinned snapshot; these are the exact inputs whose
        # real Python result the snapshot records.
        probe_params = {
            "handoff.fail": {"session_id": _FIXED_SESSION_ID, "error": "probe timeout"},
            "image.detach": {"session_id": _FIXED_SESSION_ID, "path": _ABSENT_ID},
            "session.undo": {"session_id": _FIXED_SESSION_ID},
            "session.title": {"session_id": _FIXED_SESSION_ID, "title": _FIXED_TITLE},
            "session.interrupt": {"session_id": _FIXED_SESSION_ID},
            "terminal.resize": {"session_id": _FIXED_SESSION_ID, "cols": _FIXED_COLS},
            "approval.received": {"session_id": _FIXED_SESSION_ID, "request_id": _ABSENT_ID},
            "session.set_hidden": {"session_id": _FIXED_SESSION_ID, "hidden": True},
            "clipboard.paste": {"session_id": _FIXED_SESSION_ID},
            "approval.respond": {"session_id": _FIXED_SESSION_ID, "request_id": _ABSENT_ID},
            "session.archive": {"session_id": _FIXED_SESSION_ID},
            "session.control": {"session_id": _FIXED_SESSION_ID, "action": _FIXED_GOAL_ACTION},
        }

        # A minimal, empty live-session record. These read-only / fail-open
        # handlers only consult the session's key, home, empty history and
        # empty goal/approval/clipboard state — all clean-home facts, no agent.
        session = {
            "agent": None,
            "session_key": _FIXED_SESSION_KEY,
            "history": [],
            "history_lock": threading.Lock(),
            "history_version": 0,
            "inflight_turn": None,
            "created_at": _FIXED_TIME_MS,
            "last_active": _FIXED_TIME_MS,
            "running": False,
            "attached_images": [],
            "image_counter": 0,
            "cwd": str(clean_home),
            "explicit_cwd": False,
            "cols": _FIXED_COLS,
            "slash_worker": None,
            "show_reasoning": False,
            "source": "cli",
            "tool_progress_mode": "default",
            "edit_snapshots": {},
            "tool_started_at": {},
            "profile_home": str(clean_home),
            "model_override": None,
            "transport": object(),
            "auth_user_id": None,
        }

        def resolve_authority(sid, params=None):
            """Pin the steering-authority lookup to the fixed empty session for
            this transport, so the control methods resolve a real empty state
            instead of rejecting the probe as a foreign transport.
            """
            return (object(), session)

        clean_patches = (
            patch.dict(os.environ, {"HERMES_TEST_ISOLATION": "1"}),
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            # Deterministic clean-home clipboard: no image is attached, so the
            # handler always answers the pinned "No image found" result even if
            # the recording machine happens to have a real image on its clipboard.
            patch("hermes_cli.clipboard.save_clipboard_image", lambda *a, **k: False),
            patch("hermes_cli.clipboard.has_clipboard_image", lambda *a, **k: False),
            patch("time.time", lambda: _FIXED_TIME_MS),
            # Fixed empty live-session registry + steering authority.
            patch.object(server, "_sessions", {_FIXED_SESSION_ID: session}),
            patch.object(server, "_current_session_steer_authority", resolve_authority),
            # Empty, file-backed store under the clean home for session reads.
            patch.object(server, "_profile_db", lambda *a, **k: _clean_db(clean_home)),
        )

        with ExitStack() as stack:
            for patcher in clean_patches:
                stack.enter_context(patcher)
            for name in IMPLEMENTED_METHODS:
                handler = server._methods.get(name)
                if handler is None:
                    raise RuntimeError(f"{name} has no registered Python handler")
                response = handler(1, dict(probe_params[name]))
                if "error" in response:
                    raise RuntimeError(f"{name} probe returned an error: {response['error']}")
                result = METHODS[name].result
                payloads[name] = _wire(result.model_validate(response["result"]))
    finally:
        if token is not None:
            reset_hermes_home_override(token)

    # Pin the unavoidable echo / host-dependent stamps explicitly AFTER
    # validation, as in gen_rpc_batch_g_fixtures.py. A sibling generator that
    # changed a probe constant cannot drift the committed fixture.
    for method, key, value in (
        ("session.set_hidden", "session_key", _FIXED_SESSION_KEY),
        ("session.archive", "session_key", _FIXED_SESSION_KEY),
        ("session.title", "title", _FIXED_TITLE),
        ("terminal.resize", "cols", _FIXED_COLS),
        ("clipboard.paste", "message", _CLIPBOARD_MESSAGE),
    ):
        payload = payloads.get(method)
        if isinstance(payload, dict):
            payload[key] = value
    archive = payloads.get("session.archive")
    if isinstance(archive, dict):
        archive["archived"] = True
    title = payloads.get("session.title")
    if isinstance(title, dict):
        title["pending"] = False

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
