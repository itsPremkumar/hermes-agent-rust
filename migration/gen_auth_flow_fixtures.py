"""Record deterministic auth-flow fixtures from pinned Python pure helpers (F3-Auth).

Every case is side-effect free; the impure facts (clock, HTTP response, stored
credential) are injected as plain values so the Rust port in
``rust/hermes_providers/src/auth_flow.rs`` can replay them byte-equal. Real
network, keychain and credential-file writes are deliberately NOT exercised.

Sources:
  * `providers/base.py` — `auth_type` taxonomy (the `AuthMode` wire strings).
  * `hermes_cli/auth_device_flow.py` — `_pkce_code_challenge` and the device
    token POST body shape.
  * `hermes_cli/auth_codex_browser.py` — `_codex_browser_authorize_url` and the
    authorization-code exchange body shape.
  * `hermes_cli/auth.py` — `_is_expiring` (clock injected via `time.time`).
  * `hermes_cli/auth_error_copy.py` — `is_device_code_expired`.
  * `hermes_cli/auth.py::resolve_provider` — the documented credential rung
    order (env > auth.json > runtime); recorded from a small pure reference
    model because the production resolver itself reads env/fs.
"""

from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import hermes_cli.auth as auth
import hermes_cli.auth_codex_browser as cxb
import hermes_cli.auth_device_flow as adf
import hermes_cli.auth_error_copy as aec
from hermes_cli.auth_constants import DEVICE_CODE_GRANT_TYPE
from providers.base import ProviderProfile

OUT = Path(__file__).resolve().parent / "fixtures" / "auth_flow.json"

NOW_MS = 1_700_000_000_000
NOW_S = NOW_MS / 1000


def _compact(obj: dict) -> str:
    """`json.dumps(..., separators=(',', ':'))` — the Rust replay target."""
    return json.dumps(obj, separators=(",", ":"))


def main() -> None:
    f: dict = {}

    # ── providers/base.py: AuthMode wire strings ────────────────────────────────
    # The first value is the live dataclass default; the rest are the taxonomy
    # spelled out on `ProviderProfile.auth_type` (plus the explicit GCP identity).
    default_auth_type = ProviderProfile(name="demo").auth_type
    f["auth_modes"] = [
        {"value": value, "expected": expected}
        for value, expected in (
            (default_auth_type, "api_key"),
            ("oauth_device_code", "oauth_device_code"),
            ("oauth_external", "oauth_external"),
            ("aws_sdk", "aws_sdk"),
            ("vertex", "vertex"),
            ("plugin-defined", "plugin-defined"),
        )
    ]

    # ── hermes_cli/auth_device_flow.py: PKCE challenge (verifier injected) ──────
    f["pkce_challenge"] = [
        {"verifier": verifier, "expected": adf._pkce_code_challenge(verifier)}
        for verifier in (
            "abc",
            "verifier-with-_and-~",
        )
    ]

    # ── hermes_cli/auth_codex_browser.py: authorize URL (order-sensitive) ───────
    def authorize_case(redirect_uri: str, state: str, verifier: str) -> dict:
        challenge = adf._pkce_code_challenge(verifier)
        expected = cxb._codex_browser_authorize_url(
            redirect_uri=redirect_uri, state=state, code_challenge=challenge)
        params = [
            ("response_type", "code"),
            ("client_id", cxb.CODEX_OAUTH_CLIENT_ID),
            ("redirect_uri", redirect_uri),
            ("scope", cxb.CODEX_OAUTH_BROWSER_SCOPE),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("id_token_add_organizations", "true"),
            ("state", state),
        ]
        return {"base": cxb.CODEX_OAUTH_AUTHORIZE_URL, "params": params, "expected": expected}

    f["authorize_url"] = [
        authorize_case("http://127.0.0.1:1455/auth/callback", "state-abc_123", "verifier-1"),
        authorize_case("https://client.test/cb?next=/done", "a b+c/d=e", "verifier-2"),
    ]

    # ── token request body shapes (pure dict construction) ─────────────────────
    f["token_request"] = [
        {
            "flow": "device_code",
            "token_url": cxb.CODEX_OAUTH_TOKEN_URL,
            "client_id": cxb.CODEX_OAUTH_CLIENT_ID,
            "device_code": "dev_abc-123",
            "expected_url": cxb.CODEX_OAUTH_TOKEN_URL,
            "expected_body": _compact({
                "grant_type": DEVICE_CODE_GRANT_TYPE,
                "client_id": cxb.CODEX_OAUTH_CLIENT_ID,
                "device_code": "dev_abc-123",
            }),
        },
        {
            "flow": "pkce",
            "token_url": cxb.CODEX_OAUTH_TOKEN_URL,
            "client_id": cxb.CODEX_OAUTH_CLIENT_ID,
            "redirect_uri": "http://127.0.0.1:1455/auth/callback",
            "authorization_code": "code-xyz",
            "code_verifier": "verifier-1",
            "include_state": False,
            "expected_url": cxb.CODEX_OAUTH_TOKEN_URL,
            "expected_body": _compact({
                "grant_type": "authorization_code",
                "code": "code-xyz",
                "redirect_uri": "http://127.0.0.1:1455/auth/callback",
                "client_id": cxb.CODEX_OAUTH_CLIENT_ID,
                "code_verifier": "verifier-1",
            }),
        },
        {
            "flow": "pkce",
            "token_url": "https://claude.ai/api/oauth/token",
            "client_id": "anthropic-client",
            "redirect_uri": "https://claude.ai/oauth/callback",
            "authorization_code": "code-abc#state-xyz",
            "code_verifier": "verifier-2",
            "include_state": True,
            "received_state": "state-xyz",
            "expected_url": "https://claude.ai/api/oauth/token",
            "expected_body": _compact({
                "grant_type": "authorization_code",
                "code": "code-abc",
                "redirect_uri": "https://claude.ai/oauth/callback",
                "client_id": "anthropic-client",
                "code_verifier": "verifier-2",
                "state": "state-xyz",
            }),
        },
    ]

    # ── hermes_cli/auth.py::_is_expiring (clock injected) ───────────────────────
    def refresh_case(expires_at_ms: int | None, skew_seconds: int) -> dict:
        iso = None
        if expires_at_ms is not None:
            iso = datetime.fromtimestamp(expires_at_ms / 1000, tz=timezone.utc).isoformat()
        with patch.object(auth.time, "time", lambda: NOW_S):
            expected = auth._is_expiring(iso, skew_seconds)
        return {
            "expires_at_ms": expires_at_ms,
            "now_ms": NOW_MS,
            "skew_ms": skew_seconds * 1000,
            "expected": expected,
        }

    f["refresh_needed"] = [
        refresh_case(NOW_MS + 3_600_000, 0),   # far future -> fresh
        refresh_case(NOW_MS + 30_000, 60),     # inside skew -> refresh
        refresh_case(None, 0),                 # no expiry -> refresh
    ]

    # ── hermes_cli/auth_error_copy.py::is_device_code_expired ───────────────────
    f["is_device_code_expired"] = [
        {
            "code": "device_code_timeout",
            "oauth_error_code": "",
            "expected": aec.is_device_code_expired(aec.DeviceCodeExpired()),
        },
        {
            "code": None,
            "oauth_error_code": "expired_token",
            "expected": aec.is_device_code_expired(
                aec.SignInCopyError("expired", oauth_error_code="expired_token")),
        },
    ]

    # ── credential precedence (pure reference for the documented rung order) ───
    # `hermes_cli/auth.py::resolve_provider` documents env keys above auth.json
    # above runtime-minted values; the production function reads env/fs, so the
    # fixture injects entries and applies that same total order here.
    _RANK = {"env": 0, "auth_json": 1, "runtime": 2}

    def _precedence(entries: list[dict]) -> str | None:
        usable = [entry for entry in entries if str(entry.get("value") or "").strip()]
        return min(usable, key=lambda entry: _RANK[entry["source"]])["value"] if usable else None

    precedence_entries = [
        [
            {"source": "runtime", "value": "rt-token"},
            {"source": "auth_json", "value": "aj-token"},
            {"source": "env", "value": "env-token"},
        ],
        [
            {"source": "runtime", "value": "rt-token"},
            {"source": "auth_json", "value": "aj-token"},
            {"source": "env", "value": "   "},
        ],
    ]
    f["credential_precedence"] = [
        {"entries": entries, "expected": _precedence(entries)}
        for entries in precedence_entries
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in f.values())} cases)")


if __name__ == "__main__":
    main()
