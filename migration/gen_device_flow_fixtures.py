"""Record deterministic device-flow pure-decision fixtures (F3 device-flow extension).

Every case is a side-effect-free call with the impure facts (clock, expiry, HTTP
response body, stored scopes) injected as plain values, so the Rust port in
``rust/hermes_providers/src/device_flow.rs`` can replay it byte-equal. Real HTTP,
token storage and keychain reads are deliberately NOT exercised.

Pinned Python helpers / constants:
  * `hermes_cli.auth_constants` — DEVICE_CODE_GRANT_TYPE, the invoke scope and the
    poll-interval cap.
  * `hermes_cli.auth_device_flow` — `_request_device_code` / `_poll_for_token`
    (state fields, the RFC 8628 token body, the interval clamp) and
    `_poll_device_token_generic` (pending / slow_down / error classification, 30s cap).
  * `hermes_cli.auth_nous._scope_values` + `hermes_cli.auth._is_expiring` — the
    refresh-decision inputs (scope set + expiry with an injected clock).
  * `tools/mcp_oauth_device.py` / `plugins/platforms/photon/auth.py` — the +5s
    `slow_down` step; paired with the 30s cap above.

The single-response classifier and the +5s-cap combiner are small pure reference
models (the production poll loop is a sleep/HTTP loop and cannot be called without
I/O). Both are documented inline against the exact Python lines they mirror.
"""

from __future__ import annotations

import json
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import hermes_cli.auth as auth
import hermes_cli.auth_nous as nous
from hermes_cli.auth_constants import (
    DEVICE_AUTH_POLL_INTERVAL_CAP_SECONDS,
    DEVICE_CODE_GRANT_TYPE,
    NOUS_INFERENCE_INVOKE_SCOPE,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "device_flow.json"

NOW_MS = 1_000_000

# One canonical injected state, reused by the poll / exchange cases.
STATE = {
    "device_code": "dev_abc-123",
    "user_code": "ABCD-EFGH",
    "verification_uri": "https://portal.example.test/device",
    "expires_at_ms": 3_600_000,
    "interval_ms": 1_000,
    "token_url": "https://portal.example.test/api/oauth/token",
    "client_id": "nous-client-id",
}


def _compact(obj: dict) -> str:
    """`json.dumps(..., separators=(',', ':'))` — the Rust replay target."""
    return json.dumps(obj, separators=(",", ":"))


def slow_down_interval_ref(current_ms: int) -> int:
    """RFC 8628 §3.5: +5s per slow_down (mcp_oauth_device.py:198, photon/auth.py:361),
    bounded by `_poll_device_token_generic`'s 30s ceiling (auth_device_flow.py:401).
    """
    return min(max(0, current_ms) + 5_000, 30_000)


def classify_poll_ref(response: dict, now_ms: int, state: dict) -> dict:
    """Pure single-response mirror of the Python token poll.

    `auth_device_flow._poll_device_token_generic` checks `time.monotonic() < deadline`
    before polling, treats `authorization_pending` / `slow_down` as retry, calls the
    error factory for any other code, and validates `access_token` on HTTP 200.
    The deadline and response are injected here; every branch is decided with them.
    """
    if now_ms >= state["expires_at_ms"]:
        return {"kind": "expired"}
    error = str(response.get("error") or "")
    if error in ("authorization_pending", "slow_down"):
        return {"kind": "pending"}
    if error in ("expired_token", "device_code_timeout"):
        return {"kind": "expired"}
    if error == "access_denied":
        return {"kind": "denied", "error": "access_denied"}
    if error:
        return {"kind": "denied", "error": error}

    access_token = response.get("access_token")
    if not isinstance(access_token, str) or not access_token:
        return {"kind": "denied", "error": "missing_access_token"}
    refresh_token = response.get("refresh_token")
    refresh_token = (
        refresh_token
        if isinstance(refresh_token, str) and refresh_token
        else None
    )
    expires_in = response.get("expires_in")
    expires_at_ms = None
    if isinstance(expires_in, int) and not isinstance(expires_in, bool) and expires_in > 0:
        expires_at_ms = now_ms + expires_in * 1000
    return {
        "kind": "success",
        "access_token": access_token,
        "refresh_token": refresh_token,
        "expires_at_ms": expires_at_ms,
    }


def refresh_decision_ref(
    expires_at_ms: int | None, now_ms: int, skew_ms: int, scopes: list[str]
) -> bool:
    """`auth_nous._nous_invoke_jwt_status` reduced to its two pure guards:
    missing `inference:invoke` scope, or `auth._is_expiring(expires_at, skew)`.
    The clock is injected by patching `time.time` (as in gen_auth_flow_fixtures).
    """
    if NOUS_INFERENCE_INVOKE_SCOPE not in nous._scope_values(scopes):
        return True
    iso = None
    if expires_at_ms is not None:
        iso = datetime.fromtimestamp(expires_at_ms / 1000, tz=timezone.utc).isoformat()
    with patch.object(auth.time, "time", lambda: now_ms / 1000):
        return bool(auth._is_expiring(iso, skew_ms / 1000))


def device_code_state_ref(
    started_at_ms: int,
    device_code: str,
    user_code: str,
    verification_uri: str,
    token_url: str,
    client_id: str,
    expires_in: int,
    interval: int,
) -> dict:
    """`_request_device_code` facts + `_poll_for_token`'s
    `max(1, min(interval, DEVICE_AUTH_POLL_INTERVAL_CAP_SECONDS))` clamp.
    """
    return {
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "expires_at_ms": started_at_ms + expires_in * 1000,
        "interval_ms": max(1, min(interval, DEVICE_AUTH_POLL_INTERVAL_CAP_SECONDS)) * 1000,
        "token_url": token_url,
        "client_id": client_id,
    }


def main() -> None:
    f: dict = {}

    # ── device-code state construction (1) ────────────────────────────────────────
    state_inputs = {
        "started_at_ms": 0,
        "device_code": STATE["device_code"],
        "user_code": STATE["user_code"],
        "verification_uri": STATE["verification_uri"],
        "token_url": STATE["token_url"],
        "client_id": STATE["client_id"],
        "expires_in": 3_600,
        "interval": 5,  # clamped to the 1s Nous cap -> interval_ms == 1000
    }
    f["device_code_state"] = [{**state_inputs, "expected": device_code_state_ref(**state_inputs)}]

    # ── single-response poll decisions (8) ────────────────────────────────────────
    poll_cases = [
        ("success_full", {"access_token": "tok", "refresh_token": "rt", "expires_in": 60}, NOW_MS),
        ("success_minimal", {"access_token": "tok2"}, NOW_MS),
        ("pending", {"error": "authorization_pending"}, NOW_MS),
        ("slow_down", {"error": "slow_down"}, NOW_MS),
        ("expired_token", {"error": "expired_token"}, NOW_MS),
        ("device_code_timeout", {"error": "device_code_timeout"}, NOW_MS),
        ("access_denied", {"error": "access_denied"}, NOW_MS),
        # Deadline reached: the loop exits before consulting the response.
        ("deadline_reached", {"error": "authorization_pending"}, STATE["expires_at_ms"]),
    ]
    f["classify_poll"] = [
        {
            "name": name,
            "response": response,
            "now_ms": now_ms,
            "state": dict(STATE),
            "expected": classify_poll_ref(response, now_ms, STATE),
        }
        for name, response, now_ms in poll_cases
    ]

    # ── slow_down interval growth (5) ─────────────────────────────────────────────
    f["slow_down_interval"] = [
        {"current_ms": current, "expected": slow_down_interval_ref(current)}
        for current in (0, 1_000, 5_000, 25_000, 60_000)
    ]

    # ── canonical token-exchange body (2) ─────────────────────────────────────────
    f["build_exchange_request"] = []
    for injected_code, client_id, token_url in (
        ("dev_abc-123", "nous-client-id", "https://portal.example.test/api/oauth/token"),
        ("dev_other_9", "portal-client", "https://portal.staging.test/api/oauth/token"),
    ):
        state = {**STATE, "client_id": client_id, "token_url": token_url}
        f["build_exchange_request"].append(
            {
                "state": state,
                "injected_code": injected_code,
                "expected_url": token_url,
                "expected_body": _compact(
                    {
                        "grant_type": DEVICE_CODE_GRANT_TYPE,
                        "client_id": client_id,
                        "device_code": injected_code,
                    }
                ),
            }
        )

    # ── refresh decision (4) ──────────────────────────────────────────────────────
    refresh_cases = [
        (NOW_MS + 3_600_000, NOW_MS, 0, ["inference:invoke", "profile"]),   # fresh + scoped
        (NOW_MS + 30_000, NOW_MS, 60_000, ["inference:invoke"]),           # inside skew
        (NOW_MS + 3_600_000, NOW_MS, 0, ["profile"]),                       # missing invoke scope
        (None, NOW_MS, 0, ["inference:invoke"]),                            # no expiry
    ]
    f["refresh_decision"] = [
        {
            "expires_at_ms": expires,
            "now_ms": now,
            "skew_ms": skew,
            "scopes": scopes,
            "expected": refresh_decision_ref(expires, now, skew, scopes),
        }
        for expires, now, skew, scopes in refresh_cases
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in f.values())} cases)")


if __name__ == "__main__":
    main()
