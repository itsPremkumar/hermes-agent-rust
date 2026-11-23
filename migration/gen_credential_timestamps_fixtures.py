"""Record deterministic F8 credential-timestamp pure decisions.

Every case is a side-effect-free call into the *real* pinned Python helpers with
all impure facts (wall clock, credential values, config) either injected as plain
opaque values or absent. The Rust port in
``rust/hermes_backend/src/credential_timestamps.rs`` replays these byte-equal.
No HTTP, no clock, no environment reads, no filesystem I/O and no real secrets
are involved — every stamp is an injected number or ISO string.

Pinned Python helpers actually used (no invented API):

  * ``agent/credential_pool_timestamps.py::_parse_absolute_timestamp`` — the
    sole function in that module; epoch-seconds / epoch-ms / ISO-8601 parsing.
  * ``agent/credential_pool.py::_exhausted_ttl`` — the cooldown-seconds ladder
    keyed on HTTP status, sole-credential state and the failure classifier.
  * ``agent/credential_pool.py::_exhausted_until`` — the real expiry decision
    (a parseable ``last_error_reset_at`` wins, else ``last_status_at + ttl``).
  * ``agent/credential_pool.py::_singleton_predates_entry`` — the real
    rotation/adoption decision comparing two ``last_refresh`` stamps.

The task's names ``expiry_verdict`` / ``rotation_due`` do not exist in the
Python tree; they are the Rust wrappers over the two real helpers above. Naive
ISO-8601 strings are deliberately excluded from fixtures: Python's
``datetime.timestamp()`` would resolve them against the host's local zone, so
only offset-aware forms (``Z`` or ``±HH:MM``) are recorded, which are exact.
"""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace

from agent.credential_pool import (
    FAILURE_REASON_BILLING,
    FAILURE_REASON_BILLING_UNVERIFIED,
    STATUS_EXHAUSTED,
    _exhausted_ttl,
    _exhausted_until,
    _singleton_predates_entry,
)
from agent.credential_pool_timestamps import _parse_absolute_timestamp

OUT = Path(__file__).resolve().parent / "fixtures" / "credential_timestamps.json"


def parse_case(value) -> dict:
    """`credential_pool_timestamps._parse_absolute_timestamp` on the raw fact."""
    parsed = _parse_absolute_timestamp(value)
    return {
        "name": (value if isinstance(value, str) else repr(value)),
        "value": value,
        "expected": float(parsed) if parsed is not None else None,
    }


def entry_case(facts: dict) -> dict:
    """`_exhausted_until` on a minimal injected entry; ttl is also recorded."""
    entry = SimpleNamespace(
        last_status=facts["last_status"],
        last_error_reset_at=facts.get("last_error_reset_at"),
        last_status_at=facts.get("last_status_at"),
        last_error_code=facts.get("error_code"),
        failure_reason=facts.get("failure_reason"),
        last_refresh=None,
    )
    until = _exhausted_until(entry, sole_credential=facts.get("sole_credential", False))
    ttl = _exhausted_ttl(
        facts.get("error_code"),
        sole_credential=facts.get("sole_credential", False),
        failure_reason=facts.get("failure_reason"),
    )
    # Mirror _exhausted_until's branch order using the real parse helper, so the
    # Rust verdict enum is checked against Python's actual outcome vocabulary.
    if facts["last_status"] != STATUS_EXHAUSTED:
        verdict = "not_exhausted"
    elif _parse_absolute_timestamp(facts.get("last_error_reset_at")) is not None:
        verdict = "reset_at"
    elif facts.get("last_status_at"):
        verdict = "ttl_based"
    else:
        verdict = "unknown"
    return {
        "name": facts["name"],
        "facts": facts,
        "expected": {
            "verdict": verdict,
            "until": float(until) if until is not None else None,
            "ttl_seconds": ttl,
        },
    }


def rotation_case(facts: dict) -> dict:
    """`_singleton_predates_entry` on two injected ``last_refresh`` stamps."""
    entry = SimpleNamespace(last_refresh=facts["entry_last_refresh"])
    state = {"last_refresh": facts["singleton_last_refresh"]}
    return {
        "name": facts["name"],
        "facts": facts,
        "expected": _singleton_predates_entry(state, entry),
    }


def main() -> None:
    fixture: dict = {}

    # ── parsing: the one real function in credential_pool_timestamps.py ────────
    fixture["parse_absolute_timestamp"] = [
        parse_case(value)
        for value in (
            None,                       # None -> None
            "",                         # empty string -> None
            0,                          # numeric zero -> None
            -5,                         # numeric negative -> None
            1_700_000_000,              # epoch seconds (int)
            1_700_000_000_000,          # epoch ms -> /1000
            1_700_000_000.5,            # epoch seconds (float)
            "1700000000",               # numeric string seconds
            "1700000000000",            # numeric string ms
            "0",                        # numeric string zero: NO positivity check
            "2027-01-15T00:00:00Z",     # ISO-8601, UTC
            "2027-01-15T05:30:00+05:30",  # ISO-8601, fixed offset
            "not-a-timestamp",          # invalid -> None
        )
    ]

    # ── expiry: _exhausted_until over _exhausted_ttl ───────────────────────────
    fixture["expiry_verdict"] = [
        entry_case(case)
        for case in (
            {
                "name": "not_exhausted",
                "last_status": "healthy",
                "last_error_reset_at": 1_800_000_000,
                "last_status_at": 1_799_000_000.0,
                "error_code": 429,
            },
            {
                "name": "reset_at_epoch_seconds",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": 1_800_000_000,
                "last_status_at": 1_799_000_000.0,
                "error_code": 429,
            },
            {
                "name": "reset_at_iso_string",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": "2027-01-15T00:00:00Z",
                "last_status_at": 1_799_000_000.0,
                "error_code": 402,
            },
            {
                "name": "invalid_reset_falls_back_to_ttl_429",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": "garbage",
                "last_status_at": 1_799_000_000.0,
                "error_code": 429,
            },
            {
                "name": "ttl_401",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": None,
                "last_status_at": 1_799_000_000.0,
                "error_code": 401,
            },
            {
                "name": "sole_credential_caps_ttl_429",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": None,
                "last_status_at": 1_799_000_000.0,
                "error_code": 429,
                "sole_credential": True,
            },
            {
                "name": "billing_unverified_caps_ttl",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": None,
                "last_status_at": 1_799_000_000.0,
                "error_code": 403,
                "failure_reason": FAILURE_REASON_BILLING_UNVERIFIED,
            },
            {
                "name": "unknown_no_stamps",
                "last_status": STATUS_EXHAUSTED,
                "last_error_reset_at": None,
                "last_status_at": None,
                "error_code": 500,
            },
        )
    ]

    # ── rotation: _singleton_predates_entry ────────────────────────────────────
    fixture["rotation_due"] = [
        rotation_case(case)
        for case in (
            {
                "name": "both_missing",
                "singleton_last_refresh": None,
                "entry_last_refresh": None,
            },
            {
                "name": "entry_newer_iso",
                "singleton_last_refresh": "2027-01-15T00:00:00Z",
                "entry_last_refresh": "2027-01-15T01:00:00Z",
            },
            {
                "name": "entry_newer_epoch_ms",
                "singleton_last_refresh": 1_700_000_000_000,
                "entry_last_refresh": 1_700_000_100_000,
            },
            {
                "name": "state_newer",
                "singleton_last_refresh": 1_700_000_200,
                "entry_last_refresh": 1_700_000_100,
            },
        )
    ]

    fixture["_meta"] = {
        "source_python": [
            "agent/credential_pool_timestamps.py:_parse_absolute_timestamp",
            "agent/credential_pool.py:_exhausted_ttl",
            "agent/credential_pool.py:_exhausted_until",
            "agent/credential_pool.py:_singleton_predates_entry",
        ],
        "status_exhausted": STATUS_EXHAUSTED,
        "failure_reason_billing": FAILURE_REASON_BILLING,
        "failure_reason_billing_unverified": FAILURE_REASON_BILLING_UNVERIFIED,
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixture, indent=2) + "\n", encoding="utf-8")
    total = sum(len(v) for v in fixture.values() if isinstance(v, list))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
