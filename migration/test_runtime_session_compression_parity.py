"""Freshness guard for the F8 runtime-session-compression contract fixture.

Re-derives every case from the real helpers in ``agent.runtime_session_compression``
via ``gen_runtime_session_compression_fixtures`` and compares with the committed
fixture. The Rust replay is
``rust/hermes_backend/tests/runtime_session_compression_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_session_compression_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_session_compression.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_five_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-session-compression-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.runtime_session_compression::")
    assert len(cases) == 25
    assert len({case["name"] for case in cases}) == 25
    assert {case["kind"] for case in cases} == {
        "handoff_rows",
        "session_access",
        "receipt_journal",
        "fallback_streak",
        "ineffective_count",
        "recovery_deadline",
        "archive_projection",
    }
    assert len(data["handoff_fields"]) == 38
    assert "_compressed_summary_has_user_turn" in data["handoff_fields"]
    assert "_db_persisted" not in data["handoff_fields"]  # CAS-only marker


def test_gate_vocabulary() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    assert by_name["sa_same_session"]["expected"] == "allowed"
    assert by_name["sa_in_readable_ids"]["expected"] == "allowed"
    assert by_name["sa_denied"]["expected"] == "permission_denied"
    assert by_name["sa_no_readable_ids"]["expected"] == "permission_denied"
    assert by_name["rj_no_assignment"]["expected"]["verdict"] == "pass_through"
    assert by_name["rj_parent_matches"]["expected"] == {
        "verdict": "redirected",
        "scope_session_id": "child-1",
    }
    assert by_name["rj_parent_mismatch"]["expected"]["verdict"] == "outbox_scope_mismatch"
    assert by_name["rj_parent_mismatch"]["expected"]["scope_session_id"] == "parent-1"
    assert by_name["rj_empty_parent"]["expected"]["verdict"] == "outbox_scope_mismatch"


def test_handoff_projection_contract() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    mixed = by_name["hr_mixed"]["expected"]["rows"]
    assert mixed == [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "yo", "tool_calls": []},
    ]
    non_dict = by_name["hr_non_dict_passthrough"]["expected"]["rows"]
    assert non_dict[:3] == ["opaque", 42, None]
    assert non_dict[3] == {"content": "c", "_compressed_summary_has_user_turn": True}
    assert by_name["hr_all_stripped"]["expected"]["rows"] == [{}]


def test_numeric_normalization_contract() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    assert by_name["fs_positive_int"]["expected"] == 5
    assert by_name["fs_negative_float"]["expected"] == 0  # max(0, int(-2.9))
    assert by_name["fs_padded_string"]["expected"] == 12  # int(" 12 ")
    assert by_name["fs_invalid_string"]["expected"] is None
    assert by_name["ic_positive"]["expected"] == 3
    assert by_name["ic_zero_string"]["expected"] == 0
    assert by_name["ic_null"]["expected"] is None
    assert by_name["rd_positive_float"]["expected"] == 12.5
    assert by_name["rd_negative"]["expected"] is None
    assert by_name["rd_invalid_string"]["expected"] is None
    assert by_name["rd_none"]["expected"] is None


def test_archive_projection_contract() -> None:
    by_name = {case["name"]: case for case in _committed()["cases"]}
    full = by_name["ap_full"]["expected"]
    assert full["handoff_rows"] == [{"role": "user", "content": "x"}, "opaque"]
    assert full["carried_rows"] == [{"_row_id": "r1", "content": "c", "extra": 2}]
    assert full["unresolved_rows"] == [{"content": "u", "noise": True}]
    assert full["cas_rows"] == [{"_db_persisted": True, "content": "v"}]  # junk dropped
    none = by_name["ap_none_optionals"]["expected"]
    assert none["handoff_rows"] == []
    assert none["carried_rows"] == []
    assert none["unresolved_rows"] is None
    assert none["cas_rows"] is None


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
