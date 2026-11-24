"""Freshness guard for the F8 runtime-scope contract fixture.

Re-derives every case from the real helpers in ``agent.runtime_scope`` (and the
value types in ``hermes_scope``) via ``gen_runtime_scope_fixtures`` and compares
them with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/runtime_scope_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_scope_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_scope.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-scope-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.runtime_scope::")
    assert len(cases) == 20
    assert len({case["id"] for case in cases}) == 20


def test_guard_and_bind_vocabulary() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    allowed = {
        "allowed",
        "refused_hosted",
        "reenter_bound",
        "bind_local",
        "bind_hosted",
        "keep_hosted_turn",
        "pass_through",
        "owns_scope",
        "not_owned",
    }
    for key in (
        "refuse_no_unless",
        "refuse_with_unless",
        "scope_for_profile",
        "legacy_switch",
        "owns_bound",
        "bind_scope_selection",
    ):
        assert {case["expected"][key] for case in _committed()["cases"]} <= allowed

    assert by_id["local_same_home_reenter"]["expected"]["scope_for_profile"] == "reenter_bound"
    assert by_id["local_diff_home_bind_new"]["expected"]["scope_for_profile"] == "bind_local"
    assert by_id["hosted_refuses_local_bind"]["expected"]["refuse_no_unless"] == "refused_hosted"
    assert by_id["hosted_allows_matching_unless"]["expected"]["refuse_with_unless"] == "allowed"
    assert by_id["hosted_turn_kept_for_non_turn_bind"]["expected"]["bind_scope_selection"] == (
        "keep_hosted_turn"
    )
    assert by_id["hosted_turn_replaced_by_new_turn"]["expected"]["bind_scope_selection"] == (
        "bind_hosted"
    )
    assert by_id["unbound_no_scope"]["expected"]["legacy_switch"] == "pass_through"
    assert by_id["local_diff_home_bind_new"]["expected"]["legacy_switch"] == "bind_local"


def test_identity_and_normalized_home_key_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    # `_identity` ignores turn-only fields: a turn and a non-turn of one hosted
    # scope are identity-equal.
    assert by_id["hosted_turn_replaced_by_new_turn"]["expected"]["identity_equal"] is True
    assert by_id["identity_same_kind_diff_value"]["expected"]["identity_equal"] is False
    # A local scope short-circuits the hosted guard even with a foreign unless.
    assert by_id["refuse_local_with_unless_different"]["expected"]["refuse_with_unless"] == (
        "allowed"
    )
    assert by_id["owns_hosted_is_local_false"]["expected"]["owns_bound"] == "not_owned"
    assert by_id["owns_none_home"]["expected"]["owns_bound"] == "not_owned"
    # Home-key normalization is an injected fact (`/PROFILES/A` -> `/profiles/a`).
    assert by_id["local_normcase_keys_same_home"]["expected"]["same_home"] is True
    assert by_id["unbound_no_scope"]["expected"]["same_home"] is None


def test_claim_fence_validation_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["claim_fence_valid"]["expected"]["claim_fence"] == {
        "epoch": 7,
        "generation": 3,
    }
    for case_id in ("claim_fence_epoch_zero", "claim_fence_generation_zero"):
        assert by_id[case_id]["expected"]["claim_fence"] == {"error": "ValueError"}


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "api_key",
        "C:\\Users",
        "os.environ",
        "getcwd()",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
