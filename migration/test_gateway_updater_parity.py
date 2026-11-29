"""Freshness guard for the updater / distribution Rust parity core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_updater_fixtures.py`` and compares it with the committed
``migration/fixtures/gateway_updater.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_updater_parity.rs`` (module
``rust/hermes_backend/src/gateway_updater.rs``).

The guard itself imports no project module: every source fact is read with
:mod:`ast` by the generator, and every case is produced by the generator's
pure mirror over in-memory dictionaries.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_updater_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_updater.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_seventy_three_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-updater-v1"
    assert "no env/fs/clock" in data["partial"]
    assert any("NOT duplicated here" in src for src in data["source"])
    assert len(cases) == 73
    assert len({case["id"] for case in cases}) == 73

    for case in cases:
        assert set(case["facts"]) == gen.FACT_KEYS, case["id"]
        assert set(case["facts"]["install"]) == gen.INSTALL_KEYS, case["id"]
        assert set(case["facts"]["compat"]) == gen.COMPAT_KEYS, case["id"]
        assert set(case["facts"]["settle"]) == gen.SETTLE_KEYS, case["id"]
        for stage in case["facts"]["stages"]:
            assert set(stage) == gen.STAGE_KEYS, case["id"]
        for row in case["facts"]["runtimes"]:
            assert set(row) == gen.RUNTIME_KEYS, case["id"]

        expected = case["expected"]
        assert set(expected) == gen.EXPECTED_KEYS, case["id"]
        assert set(expected["installer"]) == gen.INSTALLER_KEYS, case["id"]
        assert set(expected["stage_gate"]) == gen.GATE_KEYS, case["id"]
        assert set(expected["compat"]) == gen.COMPAT_VERDICT_KEYS, case["id"]
        assert set(expected["restart"]) == gen.RESTART_KEYS, case["id"]
        assert set(expected["receipt"]) == gen.RECEIPT_KEYS, case["id"]


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["pipeline_stages"] == [
        "plan", "snapshot", "apply", "deps", "build", "restart", "verify", "report"
    ]
    assert constants["channels"] == ["main", "stable", "canary"]
    assert constants["exit_interrupted"] == 130
    assert constants["tail_followups"] == sorted({
        "dependencies", "launchers", "build", "maintenance", "profile_sync",
        "config_migration", "completion",
    })
    assert constants["build_followups"] == ["build", "completion", "launchers"]
    assert constants["frozen_handoff"] == [
        "POST_SWAP_ENV", "continue_update_in_fresh_interpreter", "is_post_swap_child",
        "post_swap_child_env", "post_swap_command", "post_swap_python", "read_handoff", "write_handoff",
    ]
    assert constants["frozen_obligations"] == [
        "defer_manual_serve", "retain_receipt_manual_serves", "warn_pending_manual_serves",
    ]
    assert constants["frozen_env"] == "HERMES_UPDATE_POST_SWAP"
    assert constants["zip_branch"] == "main"
    assert constants["receipt_directory"] == "logs/update_receipts"
    assert constants["steward_methods"] == {"docker": "docker", "nix": "nix", "apt-termux": "apt"}
    assert constants["update_commands"] == {
        "docker": "docker pull nousresearch/hermes-agent:latest",
        "apt": "pkg upgrade hermes-agent",
    }
    assert constants["zip_preserved_top_level"] == [".env", ".git", ".venv", "node_modules", "venv"]
    assert constants["supervisor_owned_serve_backends"] == [
        "desktop", "desktop-ssh", "launchd", "service", "systemd", "windows-service"
    ]


def test_python_mirror_is_deterministic_on_every_case() -> None:
    for case in _committed()["cases"]:
        first = gen.decide(case["facts"])
        second = gen.decide(case["facts"])
        assert first == second == case["expected"], case["id"]


def test_fail_closed_refusals_and_no_side_effect_carriers() -> None:
    data = _committed()
    by_id = {case["id"]: case for case in data["cases"]}
    for cid in (
        "install_commit_build_refused", "install_owning_redirect_refused",
        "dirty_tree_refused_before_git", "stage_missing_snapshot_id", "stage_partial_snapshot",
        "compat_missing_obligation",
    ):
        assert by_id[cid]["expected"]["fail_closed"] is True, cid
        assert by_id[cid]["expected"]["verdict"] in {"refused", "blocked"}, cid
    forbidden = {
        "access_token", "refresh_token", "token", "api_key", "password", "client_secret",
        "secret_value", "credential", "api_key_value", "zip_path", "archive_path",
        "subprocess", "stdout", "stderr",
    }
    for case in data["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
        assert case["expected"]["verdict"] in {"proceed", "refused", "blocked", "owed"}, case["id"]


def test_installer_and_stage_contracts() -> None:
    by_id = {case["id"]: case["expected"] for case in _committed()["cases"]}

    assert by_id["install_git_default"]["installer"] == {
        "mode": "git", "command": "git", "channel": "stable", "reason": ""
    }
    assert by_id["zip_windows_git_failure"]["installer"]["mode"] == "zip"
    for cid in (
        "zip_dep_failure_not_git", "zip_both_failures_refused", "zip_dirty_tree_refused",
        "zip_unreadable_tree_refused", "zip_partially_moved_tree_refused", "zip_no_archive_refused",
        "zip_non_windows_refused", "zip_custom_branch_refused",
    ):
        assert by_id[cid]["installer"]["mode"] == "refused", cid
    assert by_id["channel_stamp_canary"]["installer"]["channel"] == "canary"
    assert by_id["channel_main_fork"]["installer"]["channel"] == "main"

    assert by_id["stage_next_apply"]["stage_gate"]["next_stage"] == "apply"
    assert by_id["stage_missing_snapshot_id"]["stage_gate"]["reason"] == "missing_snapshot"
    assert by_id["stage_partial_snapshot"]["stage_gate"]["reason"] == "partial_snapshot"
    assert by_id["stage_backup_off_skipped"]["stage_gate"]["next_stage"] == "apply"
    assert by_id["stage_all_complete"]["stage_gate"]["reason"] == "complete"
    assert by_id["stage_duplicate"]["stage_gate"]["reason"] == "stage_out_of_order"


def test_restart_and_receipt_contracts() -> None:
    by_id = {case["id"]: case["expected"] for case in _committed()["cases"]}

    assert by_id["restart_fleet_many"]["restart"]["restart"] == ["gateway:alpha", "gateway:beta"]
    assert by_id["restart_foreign_home_left_alone"]["restart"]["left_alone"] == [
        "gateway:other:foreign_home"
    ]
    assert by_id["restart_drain_first"]["restart"]["drain_required"] is True
    assert by_id["restart_manual_serve_deferred"]["restart"]["deferred"] == [
        "serve:default:durable_reminder"
    ]
    assert by_id["restart_systemd_serve_supervisor_owned"]["restart"]["restart"] == []
    assert by_id["restart_dedupe_and_sort"]["restart"]["restart"] == ["gateway:a", "gateway:b"]

    assert by_id["settle_clean_success"]["receipt"]["exit_code"] == 0
    assert by_id["settle_build_followup_exit_zero"]["verdict"] == "owed"
    assert by_id["settle_build_followup_exit_zero"]["receipt"]["exit_code"] == 0
    assert by_id["settle_build_followup_exit_zero"]["receipt"]["build_failed"] is True
    assert by_id["settle_user_action_partial"]["receipt"]["exit_code"] == 1
    assert by_id["settle_interrupted_130"]["receipt"]["exit_code"] == 130
    assert by_id["settle_followups_sorted"]["receipt"]["followups"] == [
        "build", "completion", "maintenance"
    ]
    for case in _committed()["cases"]:
        receipt = case["expected"]["receipt"]
        assert receipt["stage_names"] == gen.PIPELINE_STAGES or list(receipt["stage_names"]) == list(
            gen.PIPELINE_STAGES
        ), case["id"]
        assert receipt["directory"] == "logs/update_receipts", case["id"]
