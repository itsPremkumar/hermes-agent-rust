"""Freshness guard for the F8-profile-distribution pure-helper Rust parity replay.

Re-derives every case from the pinned real Python helpers in
``gen_profile_distribution_fixtures.py`` and compares it with the committed
fixture. The Rust replay is
``rust/hermes_backend/tests/profile_distribution_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_profile_distribution_fixtures as gen

FIXTURE = _HERE / "fixtures" / "profile_distribution.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the pinned-Python harness."""
    assert _committed() == gen.collect()


def test_twentythree_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == gen.SCHEMA
    assert "no git/network" in data["partial"]
    assert "no real secret values" in data["partial"]
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases), "duplicate case ids"
    assert data["user_owned_exclude"] == sorted(gen.dist.USER_OWNED_EXCLUDE)

    ops = [case["op"] for case in cases]
    assert ops.count("git_url") == 4
    assert ops.count("semver") == 3
    assert ops.count("requires") == 4
    assert ops.count("owned") == 4
    assert ops.count("owned_entry") == 3
    assert ops.count("merges") == 3
    assert ops.count("env_template") == 2


def test_all_facts_are_injected_and_secret_free() -> None:
    for case in _committed()["cases"]:
        facts = case["facts"]
        for key in (
            "path_parts",
            "path_is_private",
            "path_contains_private_store",
            "path_is_dir",
            "path_is_container",
            "distribution_owned_present",
            "entry_present",
            "env_requires",
        ):
            assert key in facts
        source = facts["source"]
        assert source == "" or source.startswith(
            ("/opaque/", "github.com/", "git@", "https://")
        )
        for req in facts["env_requires"]:
            assert req["default"] in (None, "opaque-default")
    for case in _committed()["cases"]:
        if case["op"] == "env_template":
            body = case["expected"]["body"]
            assert body.startswith("# Environment variables required")
            assert "opaque" in body or "# (optional)" not in body


def test_pins_from_real_python() -> None:
    dist = gen.dist
    # Source-kind verdict and semver scrub come from the real helpers.
    assert dist._looks_like_git_url("github.com/u/r")
    assert not dist._looks_like_git_url("/opaque/local/dist")
    assert dist._parse_semver("v1.2.3-rc1+abc") == (1, 2, 3)
    # check_hermes_requires is a bare `>=` comparison; failure raises.
    dist.check_hermes_requires("0.10.0", "0.12.0")
    try:
        dist.check_hermes_requires("2.0.0", "0.12.0")
    except dist.DistributionError:
        pass
    else:
        raise AssertionError("unsatisfied requirement must raise")

    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["git-local-directory"]["expected"]["git"] is False
    assert by_id["semver-unparseable"]["expected"]["parsed"] is None
    assert by_id["requires-bare-satisfied"]["expected"]["verdict"] == "satisfied"
    assert by_id["requires-bare-unsatisfied"]["expected"]["verdict"] == "unsatisfied"
    assert by_id["owned-cron-jobs-store"]["expected"]["installer_owned"] is False
    assert by_id["owned-cron-runtime-state"]["expected"]["installer_owned"] is True
    assert by_id["entry-legacy-user-owned-root"]["expected"]["included"] is False
    assert by_id["merges-store-ancestor"]["expected"]["merge"] is True
    body = by_id["env-template-required-and-optional"]["expected"]["body"]
    assert "API_KEY=" in body  # key name, never a secret value
    assert "# PORT=opaque-default" in body  # optional entries stay commented out


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
