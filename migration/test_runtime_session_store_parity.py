"""Freshness guard for the F8 runtime-session-store pure-contract fixture.

Re-derives every case from the four real helpers in
``agent.runtime_session_store`` via ``gen_runtime_session_store_fixtures`` and
compares it with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/runtime_session_store_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_session_store_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_session_store.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_three_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-session-store-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.runtime_session_store::")
    assert len(cases) == 23
    assert len({case["id"] for case in cases}) == 23
    assert {case["kind"] for case in cases} == {
        "is_worker_process",
        "apply_row_annotations",
        "caller_summary",
        "call_off_event_loop",
    }
    assert all(set(case) == {"id", "kind", "facts", "expected"} for case in cases)
    assert all(
        set(case["facts"])
        == {
            "worker_process",
            "messages",
            "annotations",
            "event_loop_running",
            "caller_frames",
            "caller_limit",
        }
        for case in cases
    )


def test_annotation_row_stamp_contract() -> None:
    by_id = _by_id(_committed())
    applied = by_id["annotations_set_new_key"]["expected"]
    assert applied["verdict"] == "annotations_applied"
    assert applied["messages"] == [{"role": "user", "content": "hello", "reasoning": "compacted"}]

    replaced = by_id["annotations_replace_in_place"]["expected"]["messages"]
    assert replaced == [{"role": "assistant", "content": "hello"}]
    assert list(replaced[0]) == ["role", "content"]  # in-place key order preserved

    popped = by_id["annotations_null_pops_key"]["expected"]["messages"]
    assert popped == [{"role": "assistant", "content": "x"}]
    assert by_id["annotations_null_missing_key_is_noop"]["expected"]["messages"] == [
        {"role": "user"}
    ]
    assert by_id["annotations_nested_value"]["expected"]["messages"] == [
        {"role": "tool", "parts": {"deep": [True, False]}}
    ]
    assert by_id["annotations_three_rows"]["expected"]["messages"] == [
        {"role": "user"},
        {"role": "assistant", "tag": "B"},
        {"role": "tool", "tag": "c", "extra": [1, 2]},
    ]
    for case_id in ("annotations_mismatch_second_longer", "annotations_mismatch_first_longer"):
        assert by_id[case_id]["expected"] == {"verdict": "annotation_length_mismatch"}


def test_caller_summary_contract() -> None:
    by_id = _by_id(_committed())
    assert by_id["summary_no_frames"]["expected"]["summary"] == ""
    assert (
        by_id["summary_single_external_frame"]["expected"]["summary"]
        == "gateway.relay:dispatch:17"
    )
    # Store-internal frames are skipped and do not consume the limit.
    assert by_id["summary_skips_store_frames"]["expected"]["summary"] == "tools.delegate:run:9"
    assert (
        by_id["summary_limit_counts_only_rendered_frames"]["expected"]["summary"]
        == "one:f:2 <- two:g:4"
    )
    assert by_id["summary_missing_module_is_question_mark"]["expected"]["summary"] == (
        "?:unknown:42"
    )
    assert len(
        by_id["summary_default_limit_eight"]["expected"]["summary"].split(" <- ")
    ) == 8
    assert by_id["summary_all_store_frames"]["expected"]["summary"] == ""
    assert by_id["summary_zero_limit"]["expected"]["summary"] == ""


def test_worker_and_off_loop_contract() -> None:
    by_id = _by_id(_committed())
    assert by_id["worker_owner_process"]["expected"]["value"] is False
    assert by_id["worker_registered_process"]["expected"]["value"] is True
    assert by_id["off_loop_no_running_loop"]["expected"]["verdict"] == "call_inline"
    assert by_id["off_loop_running_loop"]["expected"]["verdict"] == "hop_to_thread"
    verdicts = {
        case["expected"]["verdict"]
        for case in _committed()["cases"]
        if "verdict" in case["expected"]
    }
    assert verdicts <= {
        "call_inline",
        "hop_to_thread",
        "annotations_applied",
        "annotation_length_mismatch",
    }


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "api_key",
        "C:\\Users",
        "os.environ",
        "getcwd()",
        "sqlite",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
