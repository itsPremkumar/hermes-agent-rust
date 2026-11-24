"""Record deterministic F8 gateway-command-error decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_command_errors.rs`) is a pure decision layer over
injected facts. Every expected value here is computed by a REAL pinned Python helper in
``hermes_cli/gateway_command_errors.py`` — no copy of the guidance strings is kept in Rust:

* ``_verb_for`` — first ``start`` / ``stop`` / ``restart`` token of a ``CalledProcessError.cmd``
  (a list/tuple is scanned directly; any other object is stringified and whitespace-split).
* ``explain_service_failure`` — exception class -> guidance lines (or ``None`` for an unknown
  exception, which the caller re-raises).

The exit-code decision comes from the real caller ``hermes_cli/gateway.py::gateway_command``:
``None`` re-raises (no exit code set here); explained lines print and ``sys.exit(1)``.

No real process, environment, filesystem, clock, network or service is touched. The exception
objects are constructed from literal facts and the impure seams (systemctl, D-Bus) are never
reached. Run with the pinned test python:
  <test python> migration/gen_gateway_command_errors_fixtures.py
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli.gateway_command_errors import (  # noqa: E402
    SystemctlUnavailableError,
    _verb_for,
    explain_service_failure,
)

OUT = _REPO / "migration" / "fixtures" / "gateway_command_errors.json"


def _cpe_case(name: str, *, cmd: Any, returncode: int = 1) -> dict[str, Any]:
    """Drive the REAL helpers with an injected ``CalledProcessError`` (no systemctl run)."""
    exc = subprocess.CalledProcessError(returncode, cmd)
    lines = explain_service_failure(exc)
    is_tokens = isinstance(cmd, (list, tuple))
    return {
        "kind": "called_process_error",
        "name": name,
        "facts": {
            "exc_kind": "called_process_error",
            "cmd_shape": "tokens" if is_tokens else "text",
            "cmd_tokens": list(cmd) if is_tokens else [],
            "cmd_text": cmd if not is_tokens else "",
            "returncode": returncode,
            "details": str(exc),
        },
        "expected": {
            "lines": lines,
            "verb": _verb_for(exc),
            "verdict": "exit_1" if lines is not None else "propagate",
            "exit_code": 1 if lines is not None else None,
        },
    }


def _systemctl_case(name: str) -> dict[str, Any]:
    """Drive the REAL helpers on an injected missing-systemctl exception."""
    exc = SystemctlUnavailableError()
    lines = explain_service_failure(exc)
    return {
        "kind": "systemctl_unavailable",
        "name": name,
        "facts": {
            "exc_kind": "systemctl_unavailable",
            "cmd_shape": "none",
            "cmd_tokens": [],
            "cmd_text": "",
            "returncode": 0,
            "details": str(exc),
        },
        "expected": {
            "lines": lines,
            "verdict": "exit_1" if lines is not None else "propagate",
            "exit_code": 1 if lines is not None else None,
        },
    }


def _other_case(name: str, *, exc: BaseException) -> dict[str, Any]:
    """An exception the module does not know: the caller re-raises it."""
    lines = explain_service_failure(exc)
    return {
        "kind": "other",
        "name": name,
        "facts": {
            "exc_kind": "other",
            "cmd_shape": "none",
            "cmd_tokens": [],
            "cmd_text": "",
            "returncode": 0,
            "details": str(exc),
        },
        "expected": {
            "lines": lines,
            "verdict": "exit_1" if lines is not None else "propagate",
            "exit_code": 1 if lines is not None else None,
        },
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        # systemctl missing (1): the no-systemd next steps.
        _systemctl_case("su_missing_systemctl"),
        # CalledProcessError (15): verb extraction and message rendering across cmd shapes.
        _cpe_case("cpe_start_list", cmd=["systemctl", "start", "hermes-gateway"]),
        _cpe_case(
            "cpe_stop_list_user_flag",
            cmd=["systemctl", "--user", "stop", "hermes-gateway"],
        ),
        _cpe_case("cpe_restart_list", cmd=["systemctl", "restart", "hermes-gateway"]),
        _cpe_case("cpe_multi_verb_first_wins", cmd=["systemctl", "start", "then", "restart"]),
        _cpe_case("cpe_no_verb_defaults_start", cmd=["systemctl", "--user", "status"]),
        _cpe_case("cpe_text_cmd", cmd="systemctl --user restart hermes-gateway"),
        _cpe_case("cpe_text_extra_spaces", cmd="systemctl   stop   hermes-gateway  "),
        _cpe_case("cpe_text_no_verb", cmd="systemctl is-active"),
        _cpe_case("cpe_tuple_cmd", cmd=("systemctl", "start", "hermes-gateway")),
        _cpe_case("cpe_empty_list", cmd=[]),
        _cpe_case("cpe_empty_text", cmd=""),
        _cpe_case("cpe_verb_in_path", cmd=["/usr/bin/systemctl", "restart", "hermes-gateway"]),
        _cpe_case("cpe_case_sensitive", cmd=["systemctl", "START", "hermes-gateway"]),
        _cpe_case("cpe_returncode_1", cmd=["systemctl", "start", "hermes-gateway"], returncode=1),
        _cpe_case("cpe_returncode_127", cmd=["systemctl", "stop", "hermes-gateway"], returncode=127),
        # Unknown exceptions (4): explain_service_failure returns None -> re-raise.
        _other_case("other_runtime_error", exc=RuntimeError("systemctl is not available")),
        _other_case("other_value_error", exc=ValueError("unknown gateway failure")),
        _other_case("other_type_error", exc=TypeError("bad argument")),
        _other_case("other_user_systemd_unavailable", exc=RuntimeError("User systemd not reachable")),
    ]
    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 20, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
