"""Record deterministic gateway multiplex routing / isolation decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_multiplex.rs`) is a pure decision layer over
injected facts. Every expected value here is computed by a REAL pinned Python helper:

* ``hermes_cli/gateway_runtime_multiplex.py::multiplexer_root_for`` /
  ``implied_host_root`` / ``multiplexer_serves_home`` — the route, profile-selection and
  isolation decisions.
* ``hermes_cli/gateway_multiplex_mode.py::host_serves_named_profile`` /
  ``settled_explicit_flag`` — the boot verdict chain those helpers call.
* ``hermes_cli/profiles.py::normalize_profile_name`` — recorded-set membership.

Only the impure leaves are injected: ``named_profile_home`` (path derivation),
``profile_is_standalone`` (config read), ``explicit_multiplex_flag`` (config/env read of the
DEFAULT home) and ``gateway.status.read_runtime_status`` (gateway_state.json read). No real
process, clock, environment, filesystem, network or socket is touched. Path derivation uses
``PurePosixPath`` so fixture strings stay identical on every platform.

Run with the pinned test python:
  <test python> migration/gen_gateway_multiplex_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path, PurePosixPath
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_constants  # noqa: E402
from hermes_cli import gateway_multiplex_mode as mode  # noqa: E402
from hermes_cli import gateway_runtime_multiplex as mp  # noqa: E402
from hermes_cli import profiles as profiles_mod  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "gateway_multiplex.json"

DEFAULT = "/homes/default"
ALICE = "/homes/default/profiles/alice"


def _case(
    name: str,
    *,
    home: str,
    is_named: bool,
    standalone: bool,
    explicit: bool | None,
    status: dict[str, Any] | None,
) -> dict[str, Any]:
    """Drive the REAL helpers with only the impure leaves injected as facts."""
    home_path = PurePosixPath(home)
    named_home = PurePosixPath(home) if is_named else None
    fake_status = SimpleNamespace(read_runtime_status=lambda _path: status)

    with (
        patch.object(hermes_constants, "named_profile_home", lambda _h: named_home),
        patch.object(profiles_mod, "profile_is_standalone", lambda _h: standalone),
        patch.object(mode, "explicit_multiplex_flag", lambda _h: explicit),
        patch.dict(sys.modules, {"gateway.status": fake_status}),
    ):
        root = mp.multiplexer_root_for(home_path)
        implied = mp.implied_host_root(home_path)
        serves = mp.multiplexer_serves_home(home_path)
        host_verdict = mode.host_serves_named_profile(home_path, home_path)
        settled = mode.settled_explicit_flag(explicit)

    if root is None:
        verdict = "not_named_profile"
    elif host_verdict is False:
        verdict = "standalone_opt_out"
    elif host_verdict is True:
        verdict = "served_by_host"
    else:
        verdict = "recorded_served" if serves is not None else "recorded_not_served"

    served = status.get("served_profiles") if isinstance(status, dict) else None
    recorded = list(served) if isinstance(served, list) else None

    return {
        "kind": "multiplex",
        "name": name,
        "facts": {
            "route_root": str(root) if root is not None else None,
            "home_standalone": standalone,
            "explicit_multiplex_flag": explicit,
            "recorded_served_profiles": recorded,
            "home_name": home_path.name,
            "home": home,
        },
        "expected": {
            "route_verdict": verdict,
            "route_root": str(serves) if serves is not None else None,
            "implied_root": str(implied) if implied is not None else None,
            "cross_allowed": serves is not None,
            "host_serves": host_verdict,
            "settled": settled,
        },
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # Not a named profile — no multiplexer applies.
    cases.append(_case(
        "mx_not_named_default_home", home=DEFAULT, is_named=False,
        standalone=False, explicit=None, status=None,
    ))
    cases.append(_case(
        "mx_not_named_unrelated_path", home="/homes/otherapp", is_named=False,
        standalone=False, explicit=True, status={"served_profiles": ["alice"]},
    ))
    cases.append(_case(
        "mx_not_named_even_if_standalone", home=DEFAULT, is_named=False,
        standalone=True, explicit=True, status={"served_profiles": ["alice"]},
    ))

    # Explicit true on the default settles the boot verdict.
    cases.append(_case(
        "mx_named_explicit_true", home=ALICE, is_named=True,
        standalone=False, explicit=True, status=None,
    ))
    cases.append(_case(
        "mx_named_explicit_true_record_not_served", home=ALICE, is_named=True,
        standalone=False, explicit=True, status={"served_profiles": ["bob"]},
    ))
    cases.append(_case(
        "mx_explicit_true_but_standalone", home=ALICE, is_named=True,
        standalone=True, explicit=True, status={"served_profiles": ["alice"]},
    ))

    # Explicit retired-false settles like unset: the recorded set decides.
    cases.append(_case(
        "mx_explicit_false_no_record", home=ALICE, is_named=True,
        standalone=False, explicit=False, status=None,
    ))
    cases.append(_case(
        "mx_explicit_false_recorded_served", home=ALICE, is_named=True,
        standalone=False, explicit=False, status={"served_profiles": ["default", "alice"]},
    ))
    cases.append(_case(
        "mx_explicit_false_recorded_not_served", home=ALICE, is_named=True,
        standalone=False, explicit=False, status={"served_profiles": ["default", "bob"]},
    ))
    cases.append(_case(
        "mx_explicit_false_recorded_empty", home=ALICE, is_named=True,
        standalone=False, explicit=False, status={"served_profiles": []},
    ))

    # Unset flag: same fallback, plus implied_host_root ignores the record.
    cases.append(_case(
        "mx_unset_empty_status", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={},
    ))
    cases.append(_case(
        "mx_unset_missing_status", home=ALICE, is_named=True,
        standalone=False, explicit=None, status=None,
    ))
    cases.append(_case(
        "mx_unset_recorded_served", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={"served_profiles": ["alice"]},
    ))
    cases.append(_case(
        "mx_unset_recorded_not_served", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={"served_profiles": ["bob"]},
    ))
    cases.append(_case(
        "mx_unset_recorded_multi_profile", home=ALICE, is_named=True,
        standalone=False, explicit=None,
        status={"served_profiles": ["default", "bob", "alice", "carol"]},
    ))

    # normalize_profile_name: case-insensitive membership and blank-entry filter.
    cases.append(_case(
        "mx_recorded_uppercase", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={"served_profiles": ["ALICE"]},
    ))
    cases.append(_case(
        "mx_recorded_titlecase", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={"served_profiles": ["Alice"]},
    ))
    cases.append(_case(
        "mx_recorded_blank_entry_filtered", home=ALICE, is_named=True,
        standalone=False, explicit=False, status={"served_profiles": ["", "alice"]},
    ))
    cases.append(_case(
        "mx_home_name_default_normalized", home="/homes/default/profiles/Default",
        is_named=True, standalone=False, explicit=None,
        status={"served_profiles": ["default"]},
    ))

    # Malformed / adversarial records fail closed.
    cases.append(_case(
        "mx_recorded_not_a_list", home=ALICE, is_named=True,
        standalone=False, explicit=None, status={"served_profiles": {"alice": True}},
    ))
    cases.append(_case(
        "mx_standalone_denies_even_if_recorded", home=ALICE, is_named=True,
        standalone=True, explicit=None, status={"served_profiles": ["alice"]},
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 21, len(cases)
    assert len({case["name"] for case in cases}) == len(cases), "duplicate case names"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
