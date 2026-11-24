"""Freshness guard for the F8 runtime-session-child pure-contract fixture.

Re-derives every case from the four real defs in
``agent.runtime_session_child`` via ``gen_runtime_session_child_fixtures`` and
compares it with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/runtime_session_child_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_runtime_session_child_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "runtime_session_child.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_five_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-runtime-session-child-v1"
    assert "no process spawn" in data["partial"]
    assert data["source"].startswith("agent.runtime_session_child::")
    assert len(cases) == 25
    assert len({case["id"] for case in cases}) == 25
    assert {case["kind"] for case in cases} == {
        "reserved_session_id",
        "create_session",
        "close",
        "reserve_child_store",
    }
    assert all(set(case) == {"id", "kind", "facts", "expected"} for case in cases)
    assert all(
        set(case["facts"])
        == {
            "scope",
            "create_session_id",
            "create_source",
            "create_fields",
            "outbox_closed",
            "failure",
            "reserve_result",
            "secret",
            "parent_scope",
            "outbox_parent",
        }
        for case in cases
    )
    assert all(
        set(case["expected"])
        == (
            {"verdict", "value"}
            if case["kind"] == "reserved_session_id"
            else {"verdict", "session_id", "source", "model", "model_config", "system_prompt"}
            if case["kind"] == "create_session"
            else {"verdict", "finish", "close"}
            if case["kind"] == "close"
            else {"verdict", "request", "message", "scope", "outbox"}
        )
        for case in cases
    )


def test_create_session_forwards_only_frozen_constructor_keys() -> None:
    by_id = _by_id(_committed())
    empty = by_id["create_no_fields"]["expected"]
    assert empty == {
        "verdict": "subagent_create",
        "session_id": "child-session-1",
        "source": "subagent",
        "model": None,
        "model_config": None,
        "system_prompt": None,
    }
    assert by_id["create_model_and_prompt"]["expected"]["model"] == "test-model"
    assert by_id["create_model_and_prompt"]["expected"]["system_prompt"] == "be terse"
    assert by_id["create_all_constructor_keys"]["expected"]["model_config"] == {
        "max_iterations": 250,
        "max_tokens": 4096,
        "reasoning_config": {"effort": "high"},
        "yolo_mode": True,
    }
    assert by_id["create_filters_unknown_keys"]["expected"]["model_config"] == {
        "max_iterations": 12,
        "reasoning_config": None,
        "yolo_mode": False,
    }
    for case_id in ("create_empty_config_is_null", "create_none_config"):
        assert by_id[case_id]["expected"]["model_config"] is None
    assert by_id["create_extra_fields_dropped"]["expected"]["model"] == "m1"
    assert by_id["create_falsy_allowed_values"]["expected"]["model_config"] == {
        "yolo_mode": False,
        "max_iterations": 0,
    }


def test_close_guard_uses_python_truthiness() -> None:
    by_id = _by_id(_committed())
    for case_id in ("close_open_no_failure", "close_open_empty_failure"):
        assert by_id[case_id]["expected"] == {
            "verdict": "finish_then_close",
            "finish": True,
            "close": True,
        }
    for case_id in (
        "close_closed_no_failure",
        "close_open_with_failure",
        "close_closed_with_failure",
    ):
        assert by_id[case_id]["expected"] == {
            "verdict": "close_only",
            "finish": False,
            "close": True,
        }


def test_reserve_refusal_merge_and_outbox_contract() -> None:
    by_id = _by_id(_committed())
    assert by_id["id_present_string"]["expected"]["value"] == "agent:main"
    assert by_id["id_present_number"]["expected"]["value"] == 42
    assert by_id["id_missing"]["expected"] == {
        "verdict": "session_id_missing",
        "value": None,
    }

    basic = by_id["reserve_success_basic"]["expected"]
    assert basic["verdict"] == "child_reserved"
    assert basic["request"] == {"secret": "opaque-child-secret-fact"}
    assert basic["outbox"] == "/hermes/sessions/agent-main/child-suffix-a"
    assert basic["scope"]["secret"] == "opaque-child-secret-fact"
    assert basic["scope"]["session_id"] == "child-session-1"

    merged = by_id["reserve_success_scope_override"]["expected"]
    assert merged["scope"]["session_id"] == "new-child-session"
    assert merged["scope"]["secret"] == "opaque-child-secret-fact"
    assert merged["scope"]["profile_id"] == "satellite"
    assert merged["outbox"] == "/hermes/sessions/agent-main/child-suffix-b"
    assert by_id["reserve_multi_colon_suffix"]["expected"]["outbox"] == (
        "/hermes/sessions/agent-main/child-tail"
    )

    assert by_id["reserve_refusal_capacity"]["expected"]["message"] == (
        "the gateway owner refused another subagent: this execution already runs "
        "delegation.max_concurrent_children of them"
    )
    assert by_id["reserve_refusal_depth"]["expected"]["message"] == (
        "the gateway owner refused a subagent this deep (delegation.max_spawn_depth)"
    )
    assert by_id["reserve_refusal_unknown"]["expected"]["message"] == (
        "the gateway owner refused a subagent: maintenance_draining"
    )
    assert by_id["reserve_refusal_empty_reason"]["expected"]["message"] == (
        "the gateway owner refused a subagent: "
    )
    for case_id in ("reserve_execution_id_no_colon", "reserve_missing_child"):
        assert by_id[case_id]["expected"]["verdict"] == "reservation_incomplete"
        assert by_id[case_id]["expected"]["scope"] is None


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "C:\\Users",
        "os.environ",
        "getcwd()",
        "sqlite",
        "secrets.token_urlsafe(",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
