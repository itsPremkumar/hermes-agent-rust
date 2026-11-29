"""Freshness guard for the native APPROVAL / PERMISSION FLOW fixture.

Re-derives every case from the pinned Python sources through the generator and
compares it byte-for-byte with the committed fixture. The Rust replay is
``rust/hermes_backend/tests/gateway_approval_flow_parity.rs``.

The generator reads the sources with :mod:`ast` (never imports them) and inlines
the pure decisions over injected facts: actor authority, escalation order,
answer mapping, prompt redaction and audit-note shape. This guard fails until
the fixture is regenerated if any of those sources change.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

import gen_gateway_approval_flow_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_approval_flow.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _cases(data: dict) -> dict[str, dict]:
    return {case["name"]: case for case in data["cases"]}


def test_fixture_matches_pinned_python_sources() -> None:
    assert _committed() == gen.build_fixture()


def test_case_budget_and_unique_names() -> None:
    data = _committed()
    cases = data["cases"]
    assert 50 <= len(cases) <= 60
    assert len({case["name"] for case in cases}) == len(cases)
    assert {case["kind"] for case in cases} == {
        "prompt", "actor", "commands", "escalation", "answer", "redaction", "audit",
    }
    assert data["case_kinds"] == [
        "prompt", "actor", "commands", "escalation", "answer", "redaction", "audit",
    ]
    assert data["schema"] == "hermes-gateway-approval-flow-v1"
    assert len(data["sources"]) == 13
    assert all({"kind", "name", "input", "expected"} <= case.keys() for case in cases)


def test_prompt_deadlines_and_secret_bearing() -> None:
    cases = _cases(_committed())
    expected = {
        "prompt_approval": (300, False),
        "prompt_clarify": (300, False),
        "prompt_secret": (120, True),
        "prompt_sudo": (120, True),
        "prompt_vault_code": (180, True),
        "prompt_vault_save_login": (180, True),
        "prompt_vault_unlock_prompt": (120, True),
        "prompt_bogus_method": (0, False),
    }
    for name, (deadline, secret) in expected.items():
        verdict = cases[name]["expected"]
        assert (verdict["deadline_seconds"], verdict["secret_bearing"]) == (deadline, secret)


def test_actor_authority_records_the_refusal_ladder() -> None:
    cases = _cases(_committed())
    expected = {
        "actor_wildcard_admitted": True,
        "actor_wildcard_unadmitted_requester": True,
        "actor_wildcard_unadmitted_stranger": False,
        "actor_narrowed_stranger": False,
        "actor_narrowed_requester": True,
        "actor_narrowed_listed": True,
        "actor_narrowed_admin": True,
        "actor_slash_floor_refused": False,
        "actor_slash_floor_via_user_commands": True,
        "actor_slash_floor_deny_by_approve_holder": True,
        "actor_slash_floor_always_allowed": True,
        "actor_empty_authority_admitted": True,
        "actor_empty_authority_unadmitted": False,
        "actor_no_requester": False,
    }
    for name, allowed in expected.items():
        assert cases[name]["expected"]["allowed"] is allowed, name
    assert cases["actor_narrowed_stranger"]["expected"]["refusal"] == "Alice"
    assert cases["actor_wildcard_unadmitted_stranger"]["expected"]["refusal"] == "Alice"
    assert cases["actor_no_requester"]["expected"]["refusal"] == gen.NO_REQUESTER
    assert cases["actor_empty_authority_unadmitted"]["expected"]["refusal"] == gen.NO_REQUESTER
    assert cases["actor_slash_floor_refused"]["expected"]["refusal"] == gen.ADMIN_ONLY_PREFIX + "approve"


def test_escalation_checks_only_selected_entries() -> None:
    cases = _cases(_committed())
    assert cases["selection_oldest_refused"]["expected"] == {
        "request_ids": [], "refusal": "Alice",
    }
    assert cases["selection_explicit_ok"]["expected"] == {
        "request_ids": ["r2"], "refusal": None,
    }
    assert cases["selection_foreign_id"]["expected"] == {
        "request_ids": [], "refusal": None,
    }


def test_answer_mapping_fails_closed_and_persists_only_grants() -> None:
    cases = _cases(_committed())
    grants = ("answer_approve", "answer_approved", "answer_allow", "answer_once",
              "answer_session", "answer_always")
    for name in grants:
        verdict = cases[name]["expected"]
        assert verdict["outcome"] == "proceed" and verdict["approved_run"] is True, name
    assert cases["answer_approve"]["expected"]["canonical"] == "once"
    assert cases["answer_approve"]["expected"]["persist"] == "none"
    assert cases["answer_session"]["expected"]["persist"] == "session"
    assert cases["answer_always"]["expected"]["persist"] == "always"
    for name, reason in (
        ("answer_deny", "denied"), ("answer_timeout", "timeout"),
        ("answer_cancelled", "cancelled"), ("answer_bogus", "unrecognized"),
        ("answer_non_string", "unrecognized"),
    ):
        verdict = cases[name]["expected"]
        assert verdict["outcome"] == "deny" and verdict["reason"] == reason, name
        assert verdict["approved_run"] is False, name


def test_redaction_and_audit_never_echo_a_secret() -> None:
    cases = _cases(_committed())
    for name in ("redaction_token_flag", "redaction_env_assignment", "redaction_overlapping_spans"):
        verdict = cases[name]["expected"]
        assert verdict["leaked"] is False, name
        assert "***" in verdict["display"], name
    assert cases["redaction_no_secrets"]["expected"]["display"] == "git status"
    scrubbed = cases["audit_secret_scrubbed"]["expected"]
    assert "abc123" not in scrubbed["note"]
    assert "***" in scrubbed["note"]
    assert cases["audit_interrupted"]["expected"]["note"].endswith(", then interrupted.")
    assert cases["audit_user"]["expected"]["approved_run"] is True
    assert cases["audit_none"]["expected"]["note"] is None


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
