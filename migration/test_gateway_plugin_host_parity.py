"""Freshness guard for the plugin host / loader / API decision fixture.

Re-derives every case from the ast-pinned Python contract in
``gen_gateway_plugin_host_fixtures.py`` and compares it with the committed fixture. The Rust
replay is ``rust/hermes_backend/tests/gateway_plugin_host_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_plugin_host_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_plugin_host.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against the ast-pinned contract and the re-derived mirror."""
    assert _committed() == gen.build_fixture()


def test_fortythree_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-plugin-host-v1"
    assert "no module loading" in data["partial"]
    assert data["host_process_env"] == gen.HOST_PROCESS_ENV
    assert data["restart_budget"] == 3
    assert data["restart_window_secs"] == 600
    assert data["published_entry_count"] == gen.PUBLISHED_COUNT > 100
    assert data["valid_plugin_kinds"] == list(gen.VALID_KINDS)
    assert data["transaction_phases"] == list(gen.TXN_PHASES)
    assert data["unsupported_ctx_methods"] == list(gen.UNSUPPORTED)
    assert data["skipped_ctx_methods"] == list(gen.SKIPPED)
    assert data["ctx_facades"] == list(gen.FACADES)
    assert data["object_bases"] == list(gen.BASES)
    assert data["degraded_hooks"] == list(gen.DEGRADED)
    assert data["fact_keys"] == list(gen.FACT_KEYS)
    assert data["verdict_keys"] == list(gen.VERDICT_KEYS)
    assert len(cases) == 43
    assert len({case["id"] for case in cases}) == 43
    for case in cases:
        assert tuple(case["input"]) == gen.FACT_KEYS
        assert tuple(case["expected"]) == gen.VERDICT_KEYS


def test_kind_validation_and_enable_gates_are_covered() -> None:
    by_id = _by_id(_committed())
    assert by_id["unknown_kind_defaults"]["expected"]["kind"] == {
        "normalized": "standalone", "valid": False, "reason": "unknown_defaulted",
    }
    assert by_id["undeclared_auto_detected"]["expected"]["kind"]["reason"] == "auto_detected"
    assert by_id["kind_case_and_space_normalized"]["expected"]["kind"]["normalized"] == "backend"
    assert by_id["disabled_wins_over_enabled"]["expected"]["enable"]["reason"] == "disabled"
    assert by_id["removed_catalog_refusal"]["expected"]["enable"]["reason"] == "removed_refused"
    assert by_id["removed_with_installer_allow"]["expected"]["enable"]["active"] is True


def test_isolation_entrypoint_and_frozen_ctx_are_covered() -> None:
    by_id = _by_id(_committed())
    assert by_id["host_mode_unrouted_user_import"]["expected"]["entrypoint"]["refusal"] == (
        "unrouted_user_import"
    )
    assert by_id["host_process_never_spawns_host"]["expected"]["isolation"]["resolved_mode"] == (
        "in_process"
    )
    assert by_id["unsupported_ctx_method_in_host"]["expected"]["ctx"]["method_class"] == "unsupported"
    assert by_id["unsupported_ctx_method_in_process"]["expected"]["ctx"]["method_class"] == "public"
    assert by_id["skipped_cli_command_in_host"]["expected"]["ctx"]["registration_reason"] == (
        "skipped_in_host"
    )
    assert by_id["frozen_fields_refused"]["expected"]["ctx"]["frozen_violations"] == [
        "_manager", "spawn_task",
    ]
    assert by_id["tool_override_without_capability"]["expected"]["ctx"]["registration_reason"] == (
        "capability_not_granted"
    )
    assert by_id["provider_with_object_base"]["expected"]["ctx"]["registration_allowed"] is True


def test_boundary_and_unpublished_api_fail_closed() -> None:
    by_id = _by_id(_committed())
    for cid in (
        "unpublished_import", "published_module_underscore_name", "core_file_touch", "lint_regression",
    ):
        expected = by_id[cid]["expected"]
        assert expected["boundary"]["allowed"] is False, cid
        assert expected["fail_closed"] is True, cid
        assert any(r.startswith("boundary:") for r in expected["reasons"]), cid
    assert by_id["unpublished_import"]["expected"]["boundary"]["denied_imports"] == [
        "gateway.run.run_gateway",
    ]
    assert by_id["published_name_import"]["expected"]["boundary"]["allowed"] is True
    assert by_id["clean_bundled_register_tool"]["expected"]["fail_closed"] is False


def test_secret_handoff_and_transaction_rollback_are_covered() -> None:
    by_id = _by_id(_committed())
    assert by_id["secret_granted_hit"]["expected"]["secret"]["handoff"] == "profile_scope"
    assert by_id["secret_cross_profile"]["expected"]["secret"]["verdict"] == (
        "cross_profile_denied"
    )
    assert by_id["secret_unscoped"]["expected"]["secret"]["verdict"] == "unscoped"
    assert by_id["secret_multiplex_inactive"]["expected"]["secret"]["verdict"] == (
        "multiplex_inactive"
    )
    clean = by_id["txn_clean_commit"]["expected"]["transaction"]
    assert clean["committed"] is True
    assert clean["rollback"] == [
        "restore_target", "restore_venv", "drop_carried_files", "discard_staged",
    ]
    failed = by_id["txn_phase_failed_rollback"]["expected"]["transaction"]
    assert failed["committed"] is False
    assert failed["refusal"] == "phase_failed:digest_check"
    assert failed["rollback"] == ["restore_venv", "drop_carried_files", "discard_staged"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
