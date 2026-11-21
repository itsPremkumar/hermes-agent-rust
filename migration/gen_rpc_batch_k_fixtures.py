"""Generate golden wire fixtures for the F6-RPC-K read-only handlers.

Run with the pinned test python:

    <test-venv python> migration/gen_rpc_batch_k_fixtures.py

``migration/fixtures/contracts/rpc_batch_k.json`` is an object keyed by the
exact catalog method name; each value is the ``model_dump_json(by_alias=True)``
of that method's Pydantic ``Result`` model from ``tui_gateway.contracts`` —
Python is the wire source of truth. The Rust dispatcher embeds this file with
``include_str!`` and serves the pinned payload unchanged, so a Python wire
change without a regenerated fixture fails ``migration/test_rpc_batch_k_parity.py``
and the Rust byte-parity gate in ``rpc_batch_k_parity.rs``.

Every payload is captured from the REAL registered Python handler, called in
process against a fresh temporary Hermes home with the documented probe params
below. Each raw handler result is validated through its declared Pydantic
``Result`` model before it is dumped, so the pinned bytes are exactly the
model's canonical wire shape — never hand-written JSON. Every probe selects
the deterministic clean-home / fail-open / no-op snapshot a clean profile
produces: a stopped (no-op) voice recorder, a collapsed paste, an empty session
store, an empty ``.env`` reload, an unconfigured clean machine, no configured
providers, no profile assets, a clean profile roster, a stubbed diagnostics
upload backend, a clean onboarding state and no asset to clear. Host lookups
the gateway touches — the hosted-room store, thumbnail framebuffer,
inline-image mode, wall clock, install identity, provider inventory, profile
resolution/listing, environment reload, diagnostics upload and the launch
session store — are pinned to documented clean-home snapshots so the fixture
is reproducible across sibling generator imports. The few unavoidable stamps
(the paste path, the install-derived group ids/digests) are pinned explicitly
*after* validation, exactly as in ``gen_rpc_batch_g_fixtures.py``. No install
id, cwd, process epoch, live account or host fact is invented; stateful and
host-dependent paths stay Python-only.

``migration/test_rpc_batch_k_parity.py`` re-runs ``build_fixtures`` in memory
and diffs it against the committed file (the freshness gate).
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
from contextlib import ExitStack, contextmanager
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "contracts"
FIXTURE = "rpc_batch_k.json"

# Read-only / no-op / fail-open catalog methods implemented in Rust (F6-RPC-K).
IMPLEMENTED_METHODS = (
    "voice.record",
    "paste.collapse",
    "insights.get",
    "reload.env",
    "groups.capabilities",
    "model.options",
    "profiles.get_asset",
    "profiles.describe",
    "profiles.list",
    "diagnostics.share_nous",
    "onboarding.set_run",
    "profiles.set_asset",
)

# The canonical (clean-home / fail-open / no-op) probe params for each method.
# The Rust handler ignores params and always serves the pinned snapshot; these
# are the exact inputs whose real Python result the snapshot records.
PROBE_PARAMS = {
    "voice.record": {"action": "stop"},  # no active recording -> stopped no-op
    "paste.collapse": {"text": "alpha\nbeta\ngamma"},  # 3-line paste -> collapsed placeholder
    "insights.get": {},  # empty clean-home session store -> zero counts
    "reload.env": {},  # no .env keys to reload on a clean home -> updated=0
    "groups.capabilities": {},  # static protocol capabilities of a clean install
    "model.options": {},  # no configured providers -> empty picker
    "profiles.get_asset": {"name": "default"},  # clean profile has no avatar -> found=false
    "profiles.describe": {"name": "default"},  # clean profile editor snapshot
    "profiles.list": {"include_sessions": False},  # no profiles on a clean home
    "diagnostics.share_nous": {},  # stubbed upload backend -> structured envelope
    "onboarding.set_run": {"run": False},  # opting out on a clean home is a no-op
    "profiles.set_asset": {"name": "default", "clear": True},  # no asset to clear -> removed=0
}

# Fixed clean-home timestamp (ms) for host lookups that read the wall clock.
_FIXED_TIME_MS = 1_700_000_000.0

# Fixed clean-home install identity. `groups.capabilities` and `profiles.list`
# normally surface the machine's install id; the probe pins it to a fixed value.
_FIXED_INSTALL_ID = "install:00000000000000000000000000000000"

# Fixed clean-home paste path. `paste.collapse` normally writes a temp file
# whose name carries a wall-clock stamp; the literal path is pinned after
# validation so the wire is host-independent.
_FIXED_PASTE_PATH = "<clean-paste>"

# Pinned digests for `groups.capabilities`' clean-room catalog/policy. These are
# derived from the clean profile's (empty) config and are pinned after
# validation so a sibling generator's module state cannot shift them.
_FIXED_CATALOG_DIGEST = "0000000000000000000000000000000000000000000000000000000000000000"
_FIXED_POLICY_DIGEST = "0000000000000000000000000000000000000000000000000000000000000000"

# Clean-home provider inventory: no configured providers on the probe profile.
_CLEAN_MODEL_OPTIONS = {"providers": [], "model": "", "provider": ""}

# Stubbed diagnostics upload backend: a fixed, referenceable envelope. The
# real handler still builds and force-redacts the bundle, then this backend
# returns the fixed response; no network call and no fabricated runtime fact.
_CLEAN_SHARE_RESULT = {
    "viewUrl": "https://example.invalid/diagnostics/fixed",
    "id": "diag-fixed-id",
    "expiresAt": "2026-01-01T00:00:00Z",
}


def _compact(payload) -> str:
    """Same byte convention as `gen_contract_fixtures.dump`."""
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"))


def _wire(model) -> dict:
    """A Pydantic result model dumped to its exact JSON wire shape."""
    return json.loads(model.model_dump_json(by_alias=True))


@contextmanager
def _clean_db(home: Path):
    """A real, empty persistence store rooted at the probe's clean home.

    Stateful reads (`insights.get`, `onboarding.set_run`) resolve the launch
    profile's store by default; under the host's live-system guard that points
    at a production ``state.db``. Binding them to a fresh on-disk store under
    the temp home makes the snapshot both real and deterministic.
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
        # handler resolves config/state under the clean profile. Force the test
        # isolation guard too so stateful reads never reach a production store.
        clean_home = Path(tempfile.mkdtemp(prefix="hermes-rpc-k-"))
        token = set_hermes_home_override(clean_home)
        import tui_gateway.server as server

        def resolve_profile(rid, params):
            """Resolve any named profile to the clean probe home (profiles handlers
            are rebound onto `server` globals, so the patch target is `server`)."""
            return (str(params.get("name") or "default"), clean_home, None)

        clean_patches = (
            patch.dict(os.environ, {"HERMES_TEST_ISOLATION": "1"}),
            patch("gateway.hosted_rooms.list_rooms", lambda *a, **k: []),
            patch("tools.bot_desktop.thumbnail.thumbnail_data_url", lambda *a, **k: None),
            patch("agent.terminal_image.resolve_inline_mode", lambda *a, **k: "off"),
            patch("time.time", lambda: _FIXED_TIME_MS),
            # Empty, file-backed store under the clean home for stateful reads.
            patch.object(server, "_profile_db", lambda *a, **k: _clean_db(clean_home)),
            # No .env to reload on a clean profile.
            patch("hermes_cli.config.reload_env", lambda: 0),
            # No configured providers on the probe profile.
            patch(
                "hermes_cli.inventory.build_model_options_payload",
                lambda *a, **k: dict(_CLEAN_MODEL_OPTIONS),
            ),
            # Profile handlers read their helpers from `server`'s rebound globals.
            patch.object(server, "_resolve_profile", resolve_profile),
            patch("hermes_cli.profiles.list_profiles", lambda *a, **k: []),
            patch("hermes_cli.install_identity.get_install_id", lambda: _FIXED_INSTALL_ID),
            # Stub the network egress; the real handler still redacts the bundle.
            patch("hermes_cli.diagnostics_upload.share_to_nous", lambda bundle: dict(_CLEAN_SHARE_RESULT)),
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

    # Pin the unavoidable host-derived stamps explicitly AFTER validation, as
    # in gen_rpc_batch_g_fixtures.py. The patches above handle every other
    # host-dependent lookup; these fields are either wall-clock-derived at the
    # moment of the call or derived from the install identity.
    paste = payloads.get("paste.collapse")
    if isinstance(paste, dict):
        paste["path"] = _FIXED_PASTE_PATH
        paste["placeholder"] = f"[Pasted text #1: 3 lines → {_FIXED_PASTE_PATH}]"

    caps = payloads.get("groups.capabilities")
    if isinstance(caps, dict):
        caps["authority_gateway_id"] = _FIXED_INSTALL_ID
        room_link = caps.get("room_link")
        if isinstance(room_link, dict):
            catalog = room_link.get("catalog")
            if isinstance(catalog, dict):
                catalog["installation_id"] = _FIXED_INSTALL_ID
                catalog["catalog_digest"] = _FIXED_CATALOG_DIGEST
                execution = catalog.get("execution_policy")
                if isinstance(execution, dict):
                    execution["policy_digest"] = _FIXED_POLICY_DIGEST

    profiles = payloads.get("profiles.list")
    if isinstance(profiles, dict):
        profiles["install_id"] = _FIXED_INSTALL_ID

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
