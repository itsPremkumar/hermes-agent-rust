"""Freshness guard for the F8 safe-worker-policy contract fixture.

Re-derives every case from the real helpers in ``agent.safe_worker_policy`` via
``gen_safe_worker_policy_fixtures`` and compares them with the committed fixture.
The Rust replay is ``rust/hermes_backend/tests/safe_worker_policy_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_safe_worker_policy_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "safe_worker_policy.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_four_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-safe-worker-policy-v1"
    assert "no subprocess" in data["partial"]
    assert data["source"].startswith("agent.safe_worker_policy::")
    assert len(cases) == 24
    assert len({case["id"] for case in cases}) == 24


def test_guard_order_and_verdict_vocabulary() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # Accepted binds are the two real entry points; there is no "ask" state.
    assert by_id["ordinary_clean_bind"]["expected"]["bind"] == "bound_ordinary"
    assert by_id["bypass_safe_mode_only"]["expected"]["bind"] == "bound_bypass"

    # Flags are type-checked only on the bypass path; ordinary never inspects them.
    assert by_id["ordinary_non_bool_flags_are_ignored"]["expected"]["bind"] == "bound_ordinary"
    assert by_id["bypass_non_bool_safe_mode"]["expected"]["bind"] == "invalid_flag_type"
    assert by_id["bypass_no_flags_refused"]["expected"]["bind"] == "bypass_needs_flag"

    # Earlier guards win over later ones, in `_bind`'s source order.
    assert by_id["bypass_no_flags_beats_already_bound"]["expected"]["bind"] == "bypass_needs_flag"
    assert by_id["non_object_config_beats_already_bound"]["expected"]["bind"] == "invalid_config_type"
    assert by_id["non_finite_config_beats_already_bound"]["expected"]["bind"] == "non_finite_config"
    assert by_id["already_bound_beats_runtime_import"]["expected"]["bind"] == "already_bound"

    # Only the real `_RUNTIME_IMPORTS` names block a bind; unrelated names are inert.
    assert by_id["ordinary_runtime_import_blocks"]["expected"]["bind"] == "runtime_imports_present"
    assert by_id["multiple_runtime_imports_block"]["expected"]["bind"] == "runtime_imports_present"
    assert by_id["unrelated_import_is_inert"]["expected"]["bind"] == "bound_ordinary"

    seen = {case["expected"]["bind"] for case in _committed()["cases"]}
    assert seen <= {
        "bound_ordinary",
        "bound_bypass",
        "invalid_flag_type",
        "invalid_config_type",
        "non_finite_config",
        "bypass_needs_flag",
        "already_bound",
        "runtime_imports_present",
    }
    assert "ask" not in seen


def test_fork_and_read_decisions() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    fork = by_id["cross_fork_record_unreadable"]["expected"]
    assert fork["fork"] == "cross_fork"
    assert fork["enabled"] is False  # unreadable record fails closed
    assert fork["snapshot"] is False

    assert by_id["bypass_safe_mode_only"]["expected"]["enabled"] is True
    assert by_id["bypass_ignore_user_config_only"]["expected"]["enabled"] is False
    assert by_id["snapshot_without_safe_mode"]["expected"]["snapshot"] is True
    assert by_id["ordinary_clean_bind"]["expected"]["snapshot"] is False
    assert {case["expected"]["fork"] for case in _committed()["cases"]} <= {
        "readable",
        "cross_fork",
    }


def test_no_subprocess_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "placeholder",  # injected config payload values never reach a verdict
        '"config_json"',
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
