"""Freshness guard for the F8 runtime-self-protection contract fixture.

Re-derives every case from the real helpers in ``agent.runtime_self_protection``
via ``gen_runtime_self_protection_fixtures`` and compares them with the committed
fixture. The Rust replay is
``rust/hermes_backend/tests/runtime_self_protection_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_self_protection_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_self_protection.json"

OPS = {
    "version_spec_matches",
    "overlaps",
    "strip_prefixes",
    "cap",
    "is_directory_change",
    "is_protected_path",
    "uv_uninstall_target",
    "segment_deletes_runtime",
}


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_five_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-self-protection-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.runtime_self_protection::")
    assert len(cases) == 25
    assert len({case["id"] for case in cases}) == 25


def test_all_eight_ported_helpers_are_covered() -> None:
    cases = _committed()["cases"]
    assert {case["op"] for case in cases} == OPS
    for case in cases:
        assert set(case) == {"id", "op", "facts", "expected"}
        assert case["expected"], f"missing expected for {case['id']}"


def test_guard_decision_vocabulary() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    assert by_id["vsm_exact_version"]["expected"]["matches"] is True
    assert by_id["vsm_negative_flag"]["expected"]["matches"] is False
    assert by_id["ov_ancestor"]["expected"]["overlaps"] is True
    assert by_id["ov_sibling_prefix"]["expected"]["overlaps"] is False
    assert by_id["cap_overflow"]["expected"]["cwds"] == [
        "",
        "/c6",
        "/c7",
        "/c8",
        "/c9",
    ]
    assert by_id["strip_env_and_shell_prefixes"]["expected"]["words"] == [
        "rm",
        "-rf",
        "/x",
    ]

    descriptions = {
        case["expected"]["description"]
        for case in _committed()["cases"]
        if "description" in case["expected"]
    }
    assert descriptions <= {
        None,
        gen.DESC_INTERPRETER,
        gen.DESC_VIRTUALENV,
        gen.DESC_BASE,
        gen.UV["description"],
    }
    assert by_id["ipp_venv_descendant"]["expected"]["description"] == gen.DESC_VIRTUALENV
    assert by_id["ipp_unrelated"]["expected"]["description"] is None
    assert by_id["uv_wrong_version"]["expected"]["description"] is None
    assert by_id["seg_non_deleting_command"]["expected"]["description"] is None


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "api_key",
        "C:\\Users",
        "os.environ",
        "getcwd()",
        "pyvenv.cfg",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
