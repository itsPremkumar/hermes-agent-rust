"""Record deterministic gateway runtime ticket / discovery decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_tickets.rs`) is a pure decision layer over
injected facts. Every expected value here is computed by a REAL pinned Python helper:

* ``hermes_cli/gateway_runtime_tickets.py::_reply`` — the request -> reply code/message/expires
  decision (its ``_profile_home`` probe and ``mint`` callable are injected).
* ``gateway/runtime_bootstrap.py::TicketStore.mint`` / ``TicketStore.redeem`` — the ticket binding,
  profile-match and expiry decisions (the monotonic clock, token generator and entry store are
  injected; the real gate logic is the method itself).
* ``hermes_cli/gateway_runtime_discovery.py::_identify_response`` / ``missing_owner_state`` and
  ``hermes_cli/gateway_runtime_tickets.py::_gateway_lacks`` — the discovery verdicts (control
  socket, lock and identify payload facts are injected; no socket, fs, clock or process is read).

No real process, clock, environment, filesystem, network or socket is touched. Run with the
pinned test python:
  <test python> migration/gen_gateway_tickets_fixtures.py
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from gateway import runtime_bootstrap as _bootstrap  # noqa: E402
from hermes_cli import gateway_runtime_discovery as _discovery  # noqa: E402
from hermes_cli import gateway_runtime_tickets as _tickets  # noqa: E402
from hermes_cli.gateway_runtime_attach import TicketUnavailable  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "gateway_tickets.json"
TTL = _bootstrap.TicketStore.TTL_SECONDS
NOW = 100.0


# --------------------------------------------------------------------------- ticket reply ------
def _ticket_case(
    name: str,
    *,
    line: bytes | None,
    shape: str,
    request_id: dict[str, Any],
    purpose: str | None,
    profile: tuple[Any, ...],
    mint: tuple[Any, ...],
) -> dict[str, Any]:
    """Drive the REAL `_reply` with the profile probe and the mint callable injected."""

    def profile_home(value: str) -> Path | None:
        if profile[0] == "invalid":
            raise ValueError("not a profile name")
        if profile[0] == "missing":
            return None
        return Path(profile[1])

    def fake_mint(p: str, home: Path | None) -> str:
        if mint[0] == "ok":
            return mint[1]
        raise TicketUnavailable(mint[1], mint[2] if len(mint) > 2 else None)

    with patch.object(_tickets, "_profile_home", profile_home):
        reply = _tickets._reply(line, fake_mint)

    expected = {
        "code": "ok" if reply["ok"] else reply["error"]["code"],
        "message": None if reply["ok"] else reply["error"]["message"],
        "ticket": reply.get("ticket"),
        "expires_in": reply.get("expires_in"),
    }
    return {
        "kind": "ticket",
        "name": name,
        "facts": {
            "request_shape": shape,
            "request_id": request_id,
            "purpose": purpose,
            "profile": {
                "kind": profile[0],
                "home": profile[1] if profile[0] == "resolved" else None,
            },
            "mint": {
                "kind": mint[0],
                "ticket": mint[1] if mint[0] == "ok" else None,
                "reason": mint[1] if mint[0] == "unavailable" else None,
                "detail": mint[2] if mint[0] == "unavailable" and len(mint) > 2 else None,
            },
        },
        "expected": expected,
    }


def _line(request: Any) -> bytes:
    return json.dumps(request, separators=(",", ":")).encode()


# --------------------------------------------------------------------------- ticket store ------
def _permission_code(message: str) -> str:
    codes = {
        "invalid bootstrap ticket": "invalid_ticket",
        "expired bootstrap ticket": "expired_ticket",
        "bootstrap binding rejected": "binding_rejected",
        "bootstrap capacity exhausted": "capacity_exhausted",
    }
    return codes[message]


def _store(served: list[str]) -> _bootstrap.TicketStore:
    return _bootstrap.TicketStore("i-1", frozenset(served))


def _mint_case(
    name: str,
    *,
    profile_id: str,
    served: list[str],
    purpose: str,
    subject: str,
    scope: str,
    capacity: bool = True,
) -> dict[str, Any]:
    """Drive the REAL `TicketStore.mint` with clock/token/capacity injected."""
    store = _store(served)
    if not capacity:
        store._entries = {
            f"seed-{i}": (NOW + TTL, {}) for i in range(_bootstrap.TicketStore.MAX_ENTRIES)
        }
    with (
        patch.object(_bootstrap.time, "monotonic", return_value=NOW),
        patch.object(_bootstrap.secrets, "token_urlsafe", return_value="tk-minted"),
    ):
        try:
            store.mint(profile_id=profile_id, subject=subject, purpose=purpose, scope=scope)
            code, expires = "accepted", TTL
        except PermissionError as exc:
            code, expires = _permission_code(str(exc)), None

    return {
        "kind": "match",
        "name": name,
        "facts": {
            "match_kind": "mint",
            "served_profiles": served,
            "mint_profile_id": profile_id,
            "mint_purpose": purpose,
            "mint_subject_present": bool(subject),
            "mint_scope": scope,
            "mint_capacity_available": capacity,
        },
        "expected": {"code": code, "expires_in": expires},
    }


def _redeem_case(
    name: str,
    *,
    ticket: str | None,
    served: list[str],
    seed: bool = True,
    expires_at: float = NOW + TTL,
    grant_profile: str = "alice",
    grant_purpose: str = "interactive",
    redeem_profile: str | None = "alice",
    redeem_purpose: str = "interactive",
) -> dict[str, Any]:
    """Drive the REAL `TicketStore.redeem` with clock and entry store injected."""
    store = _store(served)
    if seed and ticket is not None:
        grant = {
            "instance_id": "i-1",
            "profile_id": grant_profile,
            "subject": "client",
            "purpose": grant_purpose,
            "capabilities": frozenset(),
            "scope": "profile",
            "refuse_restart_wait": False,
        }
        store._entries[hashlib.sha256(ticket.encode()).hexdigest()] = (expires_at, grant)
    with patch.object(_bootstrap.time, "monotonic", return_value=NOW):
        try:
            store.redeem(ticket, profile_id=redeem_profile, purpose=redeem_purpose)
            code = "accepted"
        except PermissionError as exc:
            code = _permission_code(str(exc))

    return {
        "kind": "match",
        "name": name,
        "facts": {
            "match_kind": "redeem",
            "served_profiles": served,
            "redeem_ticket": ticket,
            "redeem_entry_exists": seed and ticket is not None,
            "redeem_expires_at": expires_at,
            "redeem_now": NOW,
            "redeem_grant_profile": grant_profile,
            "redeem_grant_purpose": grant_purpose,
            "redeem_profile": redeem_profile,
            "redeem_purpose": redeem_purpose,
        },
        "expected": {"code": code},
    }


# --------------------------------------------------------------------------- discovery ---------
def _identify_components(payload: Any) -> dict[str, bool]:
    """The component facts `_identify_response` reads, derived from the injected payload."""
    if not isinstance(payload, dict):
        return {
            "identify_is_object": False,
            "identify_ok_true": False,
            "identify_protocol_one": False,
            "identify_id_one": False,
            "identify_result_is_object": False,
        }
    return {
        "identify_is_object": True,
        "identify_ok_true": payload.get("ok") is True,
        "identify_protocol_one": payload.get("protocol") == 1,
        "identify_id_one": payload.get("id") == 1,
        "identify_result_is_object": isinstance(payload.get("result"), dict),
    }


def _identify_case(name: str, *, payload: Any) -> dict[str, Any]:
    """Drive the REAL `_identify_response` on an injected control-socket reply."""
    data = (json.dumps(payload, separators=(",", ":")) + "\n").encode()
    try:
        _discovery._identify_response(data)
        code = "valid_identify"
    except _discovery.DiscoveryError as exc:
        assert exc.reason == "invalid_control_response", exc.reason
        code = "invalid_control_response"

    return {
        "kind": "discovery",
        "name": name,
        "facts": {"discovery_check": "identify_response", **_identify_components(payload)},
        "expected": {"code": code},
    }


def _gateway_lacks_case(
    name: str,
    *,
    payload: Any,
    query_fails: bool = False,
    endpoint_instance: str = "i-1",
    endpoint_profile: str = "default",
    home: str = "/homes/alice",
) -> dict[str, Any]:
    """Drive the REAL `_gateway_lacks` with the identify query injected."""
    endpoint = SimpleNamespace(
        control_home="/homes/default", instance_id=endpoint_instance, profile_id=endpoint_profile
    )
    def query(*_args: Any, **_kwargs: Any) -> Any:
        if query_fails:
            raise OSError("control down")
        return payload

    with patch.object(_discovery, "query_identify", query):
        lacks = _tickets._gateway_lacks(endpoint, Path(home))

    entries = payload.get("served_profiles") if isinstance(payload, dict) else None
    served_ids = (
        [entry.get("profile_id") if isinstance(entry, dict) else None for entry in entries]
        if isinstance(entries, list)
        else []
    )
    return {
        "kind": "discovery",
        "name": name,
        "facts": {
            "discovery_check": "gateway_lacks",
            "query_ok": not query_fails,
            "identify_instance_matches": (
                isinstance(payload, dict) and payload.get("instance_id") == endpoint_instance
            ),
            "identify_state_ready": (
                isinstance(payload, dict) and payload.get("state") == "ready"
            ),
            "identify_served_is_list": isinstance(entries, list),
            "identify_served_ids": served_ids,
            "endpoint_profile_id": endpoint_profile,
            "requested_home": home,
        },
        "expected": {"code": "gateway_lacks" if lacks else "gateway_serves"},
    }


def _missing_owner_case(name: str, *, lock_ok: bool, lock_active: bool) -> dict[str, Any]:
    """Drive the REAL `missing_owner_state` with the lock/liveness probes injected."""

    def private_lock(_lock: Path) -> None:
        if not lock_ok:
            raise _discovery.DiscoveryError("unsafe_control_permissions")

    home = Path("/homes/default")  # build before the os.name patch (pathlib factory consults it)
    # `missing_owner_state` imports this one helper at call time; a minimal fake keeps the probe
    # injected without importing the whole (heavy) gateway.status module.
    fake_status = SimpleNamespace(
        _is_gateway_runtime_lock_active_strict=lambda _lock: lock_active
    )
    with (
        patch.dict(sys.modules, {"gateway.status": fake_status}),
        patch.object(_discovery.os, "name", "posix"),
        patch.object(_discovery, "_private_lock", private_lock),
    ):
        state = _discovery.missing_owner_state(home)

    return {
        "kind": "discovery",
        "name": name,
        "facts": {
            "discovery_check": "missing_owner",
            "lock_private_ok": lock_ok,
            "lock_active": lock_active,
        },
        "expected": {"code": state},
    }


# --------------------------------------------------------------------------- cases --------------
def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # ticket reply (9): the full `_reply` code vocabulary.
    cases.append(_ticket_case(
        "tk_ok_interactive",
        line=_line({"id": 7, "purpose": "interactive"}),
        shape="object",
        request_id={"kind": "int", "value": 7},
        purpose="interactive",
        profile=("absent",),
        mint=("ok", "tk-1"),
    ))
    cases.append(_ticket_case(
        "tk_line_too_long",
        line=None,
        shape="line_too_long",
        request_id={"kind": "absent"},
        purpose=None,
        profile=("absent",),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_not_json",
        line=b'{"id":',
        shape="not_json",
        request_id={"kind": "absent"},
        purpose=None,
        profile=("absent",),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_not_object",
        line=b"[]",
        shape="not_object",
        request_id={"kind": "absent"},
        purpose=None,
        profile=("absent",),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_unsupported_purpose",
        line=_line({"id": "req-1", "purpose": "bogus"}),
        shape="object",
        request_id={"kind": "str", "value": "req-1"},
        purpose="bogus",
        profile=("absent",),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_interactive_with_profile",
        line=_line({"id": 2, "purpose": "interactive", "profile": "alice"}),
        shape="object",
        request_id={"kind": "int", "value": 2},
        purpose="interactive",
        profile=("resolved", "/homes/alice"),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_unknown_profile",
        line=_line({"id": 3, "purpose": "native-http", "profile": "ghost"}),
        shape="object",
        request_id={"kind": "int", "value": 3},
        purpose="native-http",
        profile=("missing",),
        mint=("ok", "unused"),
    ))
    cases.append(_ticket_case(
        "tk_profile_not_served",
        line=_line({"id": 4, "purpose": "native-http", "profile": "alice"}),
        shape="object",
        request_id={"kind": "int", "value": 4},
        purpose="native-http",
        profile=("resolved", "/homes/alice"),
        mint=("unavailable", _tickets.PROFILE_NOT_SERVED),
    ))
    cases.append(_ticket_case(
        "tk_ticket_unavailable_detail",
        line=_line({"id": 5, "purpose": "native-http"}),
        shape="object",
        request_id={"kind": "int", "value": 5},
        purpose="native-http",
        profile=("absent",),
        mint=("unavailable", "owner_gone", "retry soon"),
    ))

    # ticket store (8): mint binding/capacity and redeem match/expiry.
    cases.append(_mint_case(
        "mt_mint_ok",
        profile_id="alice", served=["default", "alice"], purpose="native-http",
        subject="client", scope="profile",
    ))
    cases.append(_mint_case(
        "mt_mint_host_scope_non_interactive",
        profile_id="alice", served=["default", "alice"], purpose="native-http",
        subject="client", scope="host",
    ))
    cases.append(_mint_case(
        "mt_mint_capacity_exhausted",
        profile_id="alice", served=["default", "alice"], purpose="native-http",
        subject="client", scope="profile", capacity=False,
    ))
    cases.append(_redeem_case(
        "mt_redeem_ok_named",
        ticket="tk-redeem", served=["default", "alice"],
    ))
    cases.append(_redeem_case(
        "mt_redeem_ok_any_served",
        ticket="tk-redeem", served=["default", "alice"], redeem_profile=None,
    ))
    cases.append(_redeem_case(
        "mt_redeem_invalid_ticket_too_long",
        ticket="x" * 257, served=["default", "alice"], seed=False,
    ))
    cases.append(_redeem_case(
        "mt_redeem_expired",
        ticket="tk-redeem", served=["default", "alice"], expires_at=NOW,
    ))
    cases.append(_redeem_case(
        "mt_redeem_purpose_mismatch",
        ticket="tk-redeem", served=["default", "alice"], redeem_purpose="native-http",
    ))

    # discovery (8): identify validity, served-set verdict and owner state.
    cases.append(_identify_case(
        "dv_identify_valid",
        payload={"ok": True, "protocol": 1, "id": 1,
                 "result": {"instance_id": "i-1", "state": "ready", "served_profiles": []}},
    ))
    cases.append(_identify_case("dv_identify_invalid", payload=[]))

    served_payload = {
        "instance_id": "i-1", "state": "ready",
        "served_profiles": [{"profile_id": "default"}, {"profile_id": "writer"}],
    }
    cases.append(_gateway_lacks_case("dv_gateway_lacks_true", payload=served_payload))
    cases.append(_gateway_lacks_case(
        "dv_gateway_lacks_instance_mismatch",
        payload={**served_payload, "instance_id": "i-2"},
    ))
    cases.append(_gateway_lacks_case("dv_gateway_lacks_query_error", payload=None, query_fails=True))
    cases.append(_missing_owner_case("dv_owner_starting", lock_ok=True, lock_active=True))
    cases.append(_missing_owner_case("dv_owner_absent", lock_ok=True, lock_active=False))
    cases.append(_missing_owner_case("dv_owner_inaccessible", lock_ok=False, lock_active=False))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 25, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
