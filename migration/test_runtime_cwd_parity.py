"""Freshness guard for the F8 runtime-cwd contract fixture.

Re-derives every case from the real helpers in ``agent.runtime_cwd`` via
``gen_runtime_cwd_fixtures`` and compares them with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/runtime_cwd_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_cwd_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_cwd.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_four_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-cwd-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.runtime_cwd::")
    assert len(cases) == 24
    assert len({case["id"] for case in cases}) == 24


def test_resolution_source_vocabulary_and_order() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    assert by_id["session_override_existing"]["expected"]["configured"]["verdict"] == (
        "session_override"
    )
    assert by_id["terminal_only"]["expected"]["configured"]["verdict"] == "terminal_cwd"
    assert by_id["no_cwd_anywhere"]["expected"]["configured"]["verdict"] == "unresolved"

    # A session override wins over a valid TERMINAL_CWD.
    assert by_id["both_existing_session_wins"]["expected"]["agent"]["verdict"] == (
        "session_override"
    )
    # A set-but-missing override falls through for the agent, but is final for
    # context discovery (no configured directory, so the caller falls back).
    assert by_id["session_missing_falls_to_terminal"]["expected"]["agent"]["verdict"] == (
        "terminal_cwd"
    )
    assert by_id["session_missing_final_no_terminal"]["expected"]["context"]["verdict"] == (
        "session_override_missing_final"
    )
    assert by_id["session_missing_final_no_terminal"]["expected"]["context"]["path"] is None
    # Launch-artifact callers skip the override while keeping TERMINAL_CWD.
    assert by_id["skip_session_uses_terminal"]["expected"]["context_skip_session"][
        "verdict"
    ] == "terminal_cwd"
    assert by_id["skip_session_no_terminal_is_unresolved"]["expected"][
        "context_skip_session"
    ]["verdict"] == "unresolved"

    allowed = {
        "session_override",
        "session_override_missing_final",
        "terminal_cwd",
        "unresolved",
        "launch_dir",
    }
    for key in ("configured", "agent", "context", "context_skip_session"):
        assert {case["expected"][key]["verdict"] for case in _committed()["cases"]} <= allowed


def test_fallback_and_normalization_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    assert by_id["no_cwd_anywhere"]["expected"]["agent"]["verdict"] == "launch_dir"
    assert by_id["terminal_dir_missing"]["expected"]["agent"]["verdict"] == "launch_dir"
    assert by_id["session_raw_surrounding_space"]["expected"]["declared"] == "/work/project"
    assert by_id["session_whitespace_only_falls_to_terminal"]["expected"]["declared"] == ""
    assert by_id["session_set_empty_string"]["expected"]["declared"] == ""
    # `expanduser()` is injected as components, not applied by the Rust port.
    tilde = by_id["terminal_tilde_expansion"]
    assert tilde["expected"]["agent"]["path"] == tilde["facts"]["terminal_dir_parts"]


def test_install_tree_guard_contract() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    assert by_id["install_root_exact"]["expected"]["install_tree"] is True
    assert by_id["install_descendant_deep"]["expected"]["install_tree"] is True
    assert by_id["session_existing_install_tree_is_legitimate_workspace"]["expected"][
        "install_tree"
    ] is True
    for case_id in (
        "install_sibling_shared_prefix",
        "install_ancestor_is_outside",
        "install_unrelated",
        "install_nested_sibling",
    ):
        assert by_id[case_id]["expected"]["install_tree"] is False
    assert {case["expected"]["install_tree"] for case in _committed()["cases"]} <= {
        True,
        False,
    }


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
