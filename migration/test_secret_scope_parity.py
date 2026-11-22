"""Freshness guard for the F8-secret-scope pure state machine fixture.

Re-derives every case from the pinned real ``agent.secret_scope`` harness in
``gen_secret_scope_fixtures.py`` and compares it with the committed fixture.
The Rust replay is ``rust/hermes_backend/tests/secret_scope_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_secret_scope_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "secret_scope.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the pinned-Python harness."""
    assert _committed() == gen.build_fixture()


def test_twentyfour_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-secret-scope-v1"
    assert "no env reads" in data["partial"]
    assert data["source"] == "agent/secret_scope.py::get_secret / serves_routed_profile"
    assert len(cases) == 24
    assert len({case["id"] for case in cases}) == 24  # unique ids

    ops = [case["op"] for case in cases]
    assert ops.count("resolve") == 16
    assert ops.count("set_multiplex_active") == 3
    assert ops.count("bind_profile") == 2
    assert ops.count("child_scope") == 3


def test_fail_closed_verdicts_never_consult_env() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    unscoped = by_id["unscoped_fail_closed"]["expected"]
    assert unscoped["verdict"] == "unscoped"
    assert unscoped["python_observation"] == "raised_unscoped"
    assert unscoped["env_reads"] == []

    cross = by_id["cross_profile_scope_hit_denied"]["expected"]
    assert cross["verdict"] == "cross_profile_denied"
    assert cross["env_reads"] == []  # Python suppresses env, Rust hard-denies

    cross_miss = by_id["cross_profile_scope_miss_denied"]["expected"]
    assert cross_miss["verdict"] == "cross_profile_denied"
    assert cross_miss["env_reads"] == []

    # A child of an unscoped parent inherits no scope; a read still fails closed
    # rather than falling back to os.environ.
    child = by_id["child_of_unscoped_parent"]["expected_facts"]
    assert child["bound_profile"] is None
    child_verdict = gen.python_resolve(child, "OPAQUE_KEY_A")
    assert child_verdict["verdict"] == "unscoped"
    assert child_verdict["env_reads"] == []


def test_granted_cases_cover_hit_miss_and_inheritance() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    hit = by_id["granted_scope_hit"]["expected"]
    assert hit["verdict"] == "granted"
    assert hit["key_available"] is True
    assert hit["python_observation"] == "scope_value"

    miss = by_id["granted_scope_miss_never_env"]["expected"]
    assert miss["verdict"] == "granted"
    assert miss["key_available"] is False
    assert miss["env_reads"] == []  # multiplex miss -> default, never env

    child = by_id["inherited_child_granted"]["expected"]
    assert child["verdict"] == "granted"
    assert child["python_observation"] == "scope_value"

    inherited = by_id["inherited_authorization_allows"]["expected"]
    assert inherited["verdict"] == "granted"

    inactive = by_id["multiplex_inactive_unscoped"]["expected"]
    assert inactive["verdict"] == "multiplex_inactive"
    assert inactive["python_observation"] == "default_env"  # not modelled in Rust


def test_transitions_are_pure_and_isolation_preserving() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    activated = by_id["activate_multiplex"]["expected_facts"]
    source = by_id["activate_multiplex"]["facts"]
    assert activated["multiplex_active"] is True
    assert {k: v for k, v in activated.items() if k != "multiplex_active"} == {
        k: v for k, v in source.items() if k != "multiplex_active"
    }

    rebound = by_id["bind_profile_replaces_foreign"]["expected_facts"]
    assert rebound["bound_profile"] == "beta"
    assert rebound["caller_profile"] == "beta"
    assert rebound["inherited_profiles"] == []  # no inherited rights survive
    assert rebound["available_keys"] == ["OPAQUE_KEY_B"]

    child = by_id["child_inherits_scope"]["expected_facts"]
    parent = by_id["child_inherits_scope"]["facts"]
    assert child["bound_profile"] == parent["bound_profile"]
    assert child["available_keys"] == parent["available_keys"]
    assert child["multiplex_active"] == parent["multiplex_active"]
    assert child["caller_profile"] == "alpha"
    assert child["inherited_profiles"] == ["alpha"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
