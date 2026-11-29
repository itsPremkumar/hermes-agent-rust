"""Freshness guard for the BACKUP / RESTORE / PORTABILITY pure-decision fixture.

Re-derives every case from the real Python sources via
``gen_gateway_backup_fixtures`` (whose ``ast`` asserts pin every default) and
compares them with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/gateway_backup_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_backup_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_backup.json"

_EXPECTED_COUNTS = {
    "backup_eligibility": 5,
    "snapshot_name": 2,
    "prune": 3,
    "integrity": 9,
    "restore": 9,
    "import": 9,
    "tombstone": 5,
    "archive": 5,
}


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_sources() -> None:
    """Byte-for-byte fresh against the ast-pinned, re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_forty_seven_deterministic_cases_are_recorded() -> None:
    data = _committed()
    assert data["schema"] == "hermes-gateway-backup-v1"
    assert "injected fact" in data["partial"]
    assert data["source"].startswith("hermes_cli/backup_sqlite.py::")
    assert data["kinds"] == list(gen.KINDS)
    cases = data["cases"]
    assert len(cases) == 47
    assert len({case["name"] for case in cases}) == 47
    counts = {kind: 0 for kind in gen.KINDS}
    for case in cases:
        assert case["kind"] in counts
        counts[case["kind"]] += 1
    assert counts == _EXPECTED_COUNTS


def test_ast_pinned_constants_match_the_fixture() -> None:
    committed = _committed()["constants"]
    assert committed == gen._verify_python_contract()
    assert committed == {
        "default_timeout_seconds": 10.0,
        "default_integrity_check_max_bytes": 2 << 30,
        "sqlite_min_bytes": 100,
        "expected_schema_version": 33,
        "rollback_max_restarts": 20,
        "rollback_lock_hold_seconds": 0.25,
        "retry_horizon_seconds": 7 * 86400,
        "prune_keep_python": 2,
        "prune_keep_port": 3,
        "retired_prefix": "gateway.retired_session.v1.",
        "import_max_sessions": 500,
        "import_max_messages_per_session": 10_000,
        "import_max_total_messages": 50_000,
        "import_max_session_bytes": 5 * 1024 * 1024,
        "import_max_total_bytes": 25 * 1024 * 1024,
    }


def test_fail_closed_refusals_carry_no_success_flag() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    for name in ("be_no_source", "be_busy_deadline", "be_rollback_writer", "be_rollback_hold"):
        assert by_name[name]["expected"]["allowed"] is False
        assert by_name[name]["expected"]["reason"] != "none"
    for name in (
        "rs_not_writable",
        "rs_integrity_failed",
        "rs_quick_check_failed",
        "rs_version_incompatible",
        "rs_ownership_conflict",
        "rs_concurrent_writer",
        "rs_epoch_unreadable",
    ):
        assert by_name[name]["expected"]["allowed"] is False
        assert by_name[name]["expected"]["reason"] != "none"
    for name in ("ar_unreadable", "ar_bad_magic", "ar_integrity_failed", "ar_version_incompatible"):
        assert by_name[name]["expected"]["admitted"] is False
        assert by_name[name]["expected"]["refusal"] != "none"


def test_skip_existing_retired_fence_and_tombstone_contract() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    clean = by_name["im_clean_skips"]["expected"]
    assert (clean["ok"], clean["imported"], clean["skipped"], clean["detached"]) == (True, 2, 1, 1)
    fenced = by_name["im_retired"]["expected"]
    assert fenced["ok"] is False
    assert fenced["errors"] == ["retired_fence"]
    assert (fenced["imported"], fenced["skipped"]) == (0, 0)
    assert by_name["im_multi_error"]["expected"]["errors"] == [
        "too_many_sessions",
        "duplicate_id",
        "retired_fence",
    ]
    assert by_name["tb_fresh_sweep"]["expected"]["reclaim"] is False
    assert by_name["tb_expired_sweep"]["expected"]["reclaim"] is True
    assert by_name["tb_no_expiry"]["expected"]["reclaim"] is False
    assert by_name["tb_permanent_fence_no_sweep"]["expected"]["import_fenced"] is True


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in ("OPENAI_API_KEY", "api_key", "C:\\Users", "os.environ", "getcwd()"):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
