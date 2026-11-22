"""Freshness guard for the F8-profile-identity pure-helper Rust parity replay.

Re-derives every case from the pinned real Python helpers in
``gen_profile_identity_fixtures.py`` and compares it with the committed fixture.
The Rust replay is ``rust/hermes_backend/tests/profile_identity_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_profile_identity_fixtures as gen
from gateway.profile_routing import ProfileRoute
from hermes_cli.profiles import normalize_profile_name, validate_profile_name

FIXTURE = _HERE / "fixtures" / "profile_identity.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the pinned-Python harness."""
    assert _committed() == gen.collect()


def test_twentyfour_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == gen.SCHEMA
    assert "no env reads" in data["partial"]
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases), "duplicate case ids"

    ops = [case["op"] for case in cases]
    assert ops.count("validate") == 4
    assert ops.count("derive") == 3
    assert ops.count("config") == 6
    assert ops.count("config_decision") == 2
    assert ops.count("control_answer") == 2
    assert ops.count("route") == 7


def test_all_home_values_are_injected_opaque_paths() -> None:
    for case in _committed()["cases"]:
        facts = case["facts"]
        assert facts["hermes_home"] == gen.HERMES_HOME
        assert facts["profiles_root"] == gen.PROFILES_ROOT
        expected = case["expected"]
        if "home" in expected and expected["home"] is not None:
            assert expected["home"].startswith("/opaque/home")


def test_validation_pin_edges_from_real_python() -> None:
    # The canonical regex is `^[a-z0-9][a-z0-9_-]{0,63}$` with Python's
    # trailing-newline `$` quirk; the Rust port mirrors both.
    validate_profile_name("a" * 64)
    validate_profile_name("x\n")
    assert normalize_profile_name("My-Work") == "my-work"
    assert normalize_profile_name("DEFAULT") == "default"
    for bad in ("a" * 65, "-abc", "abc.def", "UPPER"):
        try:
            validate_profile_name(bad)
        except ValueError:
            pass
        else:
            raise AssertionError(f"{bad!r} should not validate strictly")

    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["validate-uppercase-strict"]["expected"]["verdict"] == "invalid_format"
    assert by_id["validate-reserved-name"]["expected"]["verdict"] == "reserved"
    # `get_profile_dir` checks the regex only, so a pre-reserved dir still resolves.
    assert by_id["derive-reserved-home"]["expected"]["canonical"] is None
    assert by_id["derive-reserved-home"]["expected"]["home"] == (
        gen.PROFILES_ROOT + "/hermes"
    )


def test_config_precedence_pin_from_real_python() -> None:
    defaults = {"model": {"default": "base"}, "agent": {"max_turns": 10}}
    gen._merge_file_config(defaults, {"agent": None})
    assert defaults["agent"]["max_turns"] == 10  # None section keeps defaults
    gen._merge_file_config(defaults, {"max_turns": 7})
    assert defaults["agent"]["max_turns"] == 7  # legacy root-level fallback

    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["config-file-model-override"]["expected"]["value"] == gen.tagged(
        "fast"
    )
    assert by_id["config-legacy-model-promotion"]["expected"]["value"] == gen.tagged(
        "legacy"
    )
    assert by_id["config-missing-key"]["expected"]["value"] == gen.tagged(None)
    assert by_id["config-decision-migrate"]["expected"]["migrate_calls"] == 1
    assert by_id["config-decision-no-tooling"]["expected"]["migrate_calls"] == 0


def test_routing_pin_from_real_python() -> None:
    route = ProfileRoute(name="r", platform="discord", profile="p", user_id="1")
    assert route.specificity == 16
    assert (
        ProfileRoute(
            name="g",
            platform="discord",
            profile="p",
            guild_id="g",
            chat_id="c",
            thread_id="t",
            user_id="u",
        ).specificity
        == 30
    )  # 2 + 4 + 8 + 16

    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["route-user-id-specificity"]["expected"] == {
        "chosen": "beta",
        "specificity": 16,
    }
    assert by_id["route-no-match-default"]["expected"]["chosen"] is None
    assert by_id["route-whatsapp-alias"]["expected"]["chosen"] == "wa-profile"
    # Invalid route names are skipped by the real parser, not carried into facts.
    wa = by_id["route-invalid-profile-name-skipped"]
    assert wa["expected"]["chosen"] == "delta"
    assert all(route["profile"] != "Bad Name" for route in wa["facts"]["routes"])


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
