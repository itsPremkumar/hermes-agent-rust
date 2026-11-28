"""Freshness guard for the generated gateway-ACP decision fixture.

Re-collects every case from the pinned Python sources (read with ``ast`` and literal source
assertions) and asserts the committed bytes are unchanged, so a change to any ACP adapter
decision source cannot drift the Rust replay silently. The Rust side lives in
``rust/hermes_backend/tests/gateway_acp_parity.rs``; no ACP service, socket, clock or pydantic
model is imported.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
FIXTURE = MIGRATION / "fixtures" / "gateway_acp.json"


def _recorded() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_gateway_acp_fixture_matches_pinned_sources() -> None:
    generator = importlib.import_module("gen_gateway_acp_fixtures")
    assert _recorded() == generator.build_fixture(), (
        "gateway_acp.json is stale — regenerate with gen_gateway_acp_fixtures.py"
    )


def test_gateway_acp_fixture_counts_and_allowlists() -> None:
    doc = _recorded()
    assert doc["meta"]["counts"] == {
        "capability": 5,
        "route": 7,
        "session_flow": 16,
        "permission": 11,
        "updates": 7,
        "plan": 6,
        "cancel": 10,
        "tools": 10,
        "elicitation": 7,
        "total": 79,
    }
    assert sum(len(doc[name]) for name in doc["meta"]["core_names"]) == 79
    for name in doc["meta"]["core_names"]:
        assert len(doc[name]) == doc["meta"]["counts"][name]
    assert len(doc["meta"]["fact_keys"]) == 49
    assert doc["meta"]["core_names"] == [
        "capability",
        "route",
        "session_flow",
        "permission",
        "updates",
        "plan",
        "cancel",
        "tools",
        "elicitation",
    ]
    assert doc["shapes"]["plan_status"]["cancelled"] == "completed"
    assert doc["shapes"]["option_approvals"] == {
        "allow_once": "once",
        "allow_session": "session",
        "allow_always": "always",
        "deny": "deny",
        "deny_always": "deny",
    }
    assert doc["meta"]["method_not_found_code"] == -32601
    assert doc["meta"]["capability_denied_reason"] == "acp_policy_unavailable"


def test_fail_closed_defaults() -> None:
    doc = _recorded()
    defaults = doc["defaults"]
    assert defaults["method"] == ""
    assert defaults["method_known"] is False
    assert defaults["acp_source"] is False
    assert defaults["editor_policy_v1"] is False
    assert defaults["allow_permanent"] is True
    assert defaults["allow_session"] is True
    assert defaults["queued_prompts"] == 0
    assert defaults["elicit_answer"] is None
    assert next(c for c in doc["capability"] if c["name"] == "defaults-fail-closed")["expected"] == {
        "FailClosed": {"reason": "acp_policy_unavailable"}
    }


def test_cancel_and_tool_projection_pin_terminal_states() -> None:
    doc = _recorded()
    cancel = {c["name"]: c["expected"] for c in doc["cancel"]}
    assert cancel["cancelled-admission"]["Terminal"]["stop_reason"] == "cancelled"
    assert cancel["failed-admission"]["Terminal"]["terminal"] == "error"
    assert cancel["foreign-admission"] == {"Ignored": {"reason": "foreign_admission"}}
    assert cancel["interrupted-suppressed"]["Terminal"]["emit_final"] is False
    assert cancel["transformed-reuses-id"]["Terminal"]["message_id_action"] == "reuse_last"
    tools = {c["name"]: c["expected"] for c in doc["tools"]}
    assert tools["abandoned-failed"]["Projected"]["status"] == "failed"
    assert tools["edit-tool-diff"]["Projected"]["content_kind"] == "diff"
    assert tools["polished-omits-raw"]["Projected"]["raw_output_included"] is False


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
