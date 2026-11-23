"""Record deterministic F8 gateway-attach decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_attach.rs`) is a pure decision layer over
injected facts. Every expected value here is computed by a REAL pinned Python helper, with
discovery/ensure/mint/socket/process/OS probes injected as fakes:

* ``hermes_cli/gateway_runtime_attach.py::attach_gateway`` — the attach / re-attach decision.
  Its ``gateway_profile_home``, ``discover_gateway_endpoint``, ``ensure_gateway_runtime``,
  ``attachable`` and ``mint_ticket`` imports are replaced by injected fakes; the real function
  still chooses the final receipt, the ensure retry and the mint call.
* ``hermes_cli/gateway_runtime_attach.py::failure_message`` — the client-visible state verdict.
* ``hermes_cli/gateway_runtime.py::attachable`` — attach eligibility (ready, or a restart's
  draining wait, with an endpoint).
* ``hermes_cli/gateway_client.py::gateway_ws_target`` + ``hermes_cli/gateway_runtime.py::
  control_home_for`` — dial-target / control-home selection (pure string facts only).
* ``gateway/runtime_contract.py::next_start_action`` — the owner-state verdict.
* ``hermes_cli/gateway_runtime_attach.py::windows_service_session`` — the elevated session-0
  warning decision (the two OS probes are injected).

No real process, clock, environment, filesystem, network or socket is touched. Run with the
pinned test python:
  <test python> migration/gen_gateway_attach_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from gateway.runtime_contract import RuntimeObservation, next_start_action  # noqa: E402
from hermes_cli import gateway_client as _client  # noqa: E402
from hermes_cli import gateway_runtime as _runtime  # noqa: E402
from hermes_cli import gateway_runtime_attach as _attach  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "gateway_attach.json"
REAL_ATTACHABLE = _runtime.attachable


def _receipt(
    state: str,
    *,
    reason: str | None = None,
    detail: str | None = None,
    endpoint: bool = True,
    api_origin: str = "http://127.0.0.1:9",
    control_home: str | None = None,
) -> SimpleNamespace:
    """An injected `GatewayDiscovery` with only the fields the real helpers read."""
    ep = (
        SimpleNamespace(api_origin=api_origin, control_home=control_home)
        if endpoint
        else None
    )
    return SimpleNamespace(state=state, reason_code=reason, detail=detail, endpoint=ep)


def _receipt_facts(receipt: SimpleNamespace) -> dict[str, Any]:
    endpoint = receipt.endpoint
    return {
        "state": receipt.state,
        "reason_code": receipt.reason_code,
        "detail": receipt.detail,
        "endpoint": endpoint is not None,
        "api_origin": endpoint.api_origin if endpoint is not None else "",
        "control_home": endpoint.control_home if endpoint is not None else None,
    }


# --------------------------------------------------------------------------- attach -------------
def _attach_case(
    name: str,
    *,
    start: bool,
    recover: bool,
    discovered: SimpleNamespace,
    ensured: SimpleNamespace,
    ticket: str | None = "tk-1",
    refuse_restart_wait: bool = False,
) -> dict[str, Any]:
    """Drive the REAL `attach_gateway` with every I/O seam injected."""
    calls: list[str] = []

    def discover(_home: Any, *, timeout: float) -> SimpleNamespace:
        calls.append("discover")
        return discovered

    def ensure(_home: Any, *, timeout: float, idle_exit: bool) -> SimpleNamespace:
        calls.append("ensure")
        return ensured

    def mint(_home: Any, _endpoint: Any) -> str | None:
        calls.append("mint")
        return ticket

    with (
        patch.object(_runtime, "gateway_profile_home", lambda home: Path(str(home))),
        patch.object(_runtime, "attachable", REAL_ATTACHABLE),
        patch.object(_runtime, "discover_gateway_endpoint", discover),
        patch.object(_runtime, "ensure_gateway_runtime", ensure),
        patch.object(_attach, "mint_ticket", mint),
    ):
        result = _attach.attach_gateway(
            "/homes/alice", start=start, recover=recover, timeout=17.0
        )

    attachable = REAL_ATTACHABLE(result.receipt)
    refused = refuse_restart_wait and result.receipt.state != "ready"
    verdict = (
        "restart_wait_refused"
        if attachable and refused
        else "attach"
        if attachable
        else "not_attachable"
    )
    return {
        "kind": "attach",
        "name": name,
        "facts": {
            "start": start,
            "recover": recover,
            "timeout": 17.0,
            "home": "/homes/alice",
            "discovered": _receipt_facts(discovered),
            "ensured": _receipt_facts(ensured),
            "ticket": ticket,
            "refuse_restart_wait": refuse_restart_wait,
        },
        "expected": {
            "verdict": verdict,
            "attachable": attachable,
            "ticket": result.ticket,
            "message": _attach.failure_message(result.receipt),
            "ensured": "ensure" in calls,
            "minted": "mint" in calls,
            "calls": calls,
        },
    }


# --------------------------------------------------------------------------- message ------------
def _message_case(name: str, *, receipt: SimpleNamespace) -> dict[str, Any]:
    """Drive the REAL `failure_message` on an injected receipt."""
    return {
        "kind": "message",
        "name": name,
        "facts": _receipt_facts(receipt),
        "expected": {"message": _attach.failure_message(receipt)},
    }


# --------------------------------------------------------------------------- start action -------
def _state_case(
    name: str,
    *,
    state: str,
    installed_service: bool = False,
    service_may_start: bool = False,
    update_paused: bool = False,
    invalid: bool = False,
) -> dict[str, Any]:
    """Drive the REAL `next_start_action` on an injected `RuntimeObservation`."""
    observation = RuntimeObservation(
        "not_a_runtime_state" if invalid else state,  # type: ignore[arg-type]
        installed_service=installed_service,
        service_may_start=service_may_start,
        update_paused=update_paused,
    )
    try:
        code = next_start_action(observation)
    except ValueError:
        code = "invalid_state"
    return {
        "kind": "state",
        "name": name,
        "facts": {
            "state": "invalid" if invalid else state,
            "installed_service": installed_service,
            "service_may_start": service_may_start,
            "update_paused": update_paused,
        },
        "expected": {"code": code},
    }


# --------------------------------------------------------------------------- target -------------
def _target_case(
    name: str,
    *,
    api_origin: str,
    ticket: str,
    home: str,
    control_home: str | None,
) -> dict[str, Any]:
    """Drive the REAL `gateway_ws_target` and `control_home_for` on injected strings."""
    endpoint = SimpleNamespace(api_origin=api_origin, control_home=control_home)
    url, protocols = _client.gateway_ws_target(endpoint, ticket)
    return {
        "kind": "target",
        "name": name,
        "facts": {
            "api_origin": api_origin,
            "ticket": ticket,
            "home": home,
            "control_home": control_home,
        },
        "expected": {
            "url": url,
            "subprotocols": protocols,
            # `Path` normalizes separators per host; the pure decision is the string choice.
            "control_home": str(
                _runtime.control_home_for(Path(home), endpoint)
            ).replace("\\", "/"),
        },
    }


# --------------------------------------------------------------------------- session ------------
def _session_case(
    name: str, *, session_id: int, elevated: bool, readable: bool = True
) -> dict[str, Any]:
    """Drive the REAL `windows_service_session` with both OS probes injected."""

    def elevated_probe() -> bool:
        if not readable:
            raise ValueError("pinned: probe unavailable")
        return elevated

    def session_probe() -> int:
        if not readable:
            raise OSError("pinned: probe unavailable")
        return session_id

    fake_acl = SimpleNamespace(process_is_elevated=elevated_probe)
    fake_host = SimpleNamespace(windows_session_id=session_probe)
    with patch.dict(
        sys.modules,
        {"hermes_dir_acl": fake_acl, "hermes_platform.host": fake_host},
    ):
        warning = _attach.windows_service_session()

    return {
        "kind": "session",
        "name": name,
        "facts": {
            "windows_session_id": session_id,
            "process_elevated": elevated,
            "session_facts_readable": readable,
        },
        "expected": {"warning": warning},
    }


# --------------------------------------------------------------------------- cases --------------
def build_cases() -> list[dict[str, Any]]:
    ready = _receipt("ready")
    absent = _receipt("absent", endpoint=False)
    starting = _receipt("starting", endpoint=False)
    restart_wait = _receipt("draining", reason="restart_wait")
    incompatible = _receipt(
        "incompatible", reason="runtime_protocol", detail="older owner", endpoint=False
    )

    cases: list[dict[str, Any]] = [
        # attach (7): start / discover / recover / restart-wait / failure branches.
        _attach_case(
            "at_start_ready",
            start=True,
            recover=False,
            discovered=absent,
            ensured=ready,
        ),
        _attach_case(
            "at_discover_ready",
            start=False,
            recover=True,
            discovered=ready,
            ensured=absent,
        ),
        _attach_case(
            "at_recover_unready",
            start=False,
            recover=True,
            discovered=starting,
            ensured=ready,
        ),
        _attach_case(
            "at_no_recover_unready",
            start=False,
            recover=False,
            discovered=starting,
            ensured=ready,
            ticket=None,
        ),
        _attach_case(
            "at_restart_wait_attachable",
            start=False,
            recover=False,
            discovered=restart_wait,
            ensured=absent,
        ),
        _attach_case(
            "at_restart_wait_refused",
            start=False,
            recover=False,
            discovered=restart_wait,
            ensured=absent,
            refuse_restart_wait=True,
        ),
        _attach_case(
            "at_start_unready",
            start=True,
            recover=False,
            discovered=absent,
            ensured=incompatible,
            ticket=None,
        ),
        # message (4): the full `failure_message` shape vocabulary.
        _message_case(
            "msg_no_detail",
            receipt=_receipt("inaccessible", reason="authorization", endpoint=False),
        ),
        _message_case("msg_no_reason", receipt=_receipt("absent", endpoint=False)),
        _message_case(
            "msg_runtime_exited",
            receipt=_receipt(
                "draining",
                reason="runtime_exited",
                detail="traceback\nsecond line",
                endpoint=False,
            ),
        ),
        _message_case(
            "msg_multiline",
            receipt=_receipt(
                "starting",
                reason="control_timeout",
                detail="  first  \n\n second ",
                endpoint=False,
            ),
        ),
        # state (8): the full `next_start_action` vocabulary.
        _state_case("sa_ready", state="ready"),
        _state_case("sa_starting", state="starting"),
        _state_case("sa_update_paused", state="ready", update_paused=True),
        _state_case("sa_absent_installed", state="absent", installed_service=True),
        _state_case(
            "sa_absent_service_may_start", state="absent", service_may_start=True
        ),
        _state_case("sa_incompatible", state="incompatible"),
        _state_case("sa_conflict", state="conflict"),
        _state_case("sa_unknown", state="absent", invalid=True),
        # target (3): scheme mapping, ticket protocol and control-home selection.
        _target_case(
            "tg_http",
            api_origin="http://127.0.0.1:9",
            ticket="t1",
            home="/homes/alice",
            control_home=None,
        ),
        _target_case(
            "tg_https_control_home",
            api_origin="https://owner.local",
            ticket="t2",
            home="/homes/alice",
            control_home="/homes/default",
        ),
        _target_case(
            "tg_https_no_control",
            api_origin="https://127.0.0.1:9443",
            ticket="t3",
            home="/homes/alice",
            control_home="",
        ),
        # session (3): the elevated session-0 start warning.
        _session_case("ss_session0_elevated", session_id=0, elevated=True),
        _session_case("ss_session1_elevated", session_id=1, elevated=True),
        _session_case(
            "ss_probe_unreadable", session_id=0, elevated=True, readable=False
        ),
    ]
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
