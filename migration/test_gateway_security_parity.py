"""Freshness guard for the security-boundaries / threat-model decision core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_security_fixtures.py`` and compares it with the committed
``migration/fixtures/gateway_security.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_security_parity.rs`` (module
``rust/hermes_backend/src/gateway_security.rs``). The Rust core is a pure
classifier: it never reads env, config, a socket, a process table or user
content, and no verdict carries text or a secret.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_security_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_security.json"
VERDICT_ORDER = (
    "boundary",
    "scope",
    "disclosure",
    "hardening",
    "guard",
    "rpc",
    "profile",
    "refusal",
    "diagnostic",
)
VERDICT_KEYS = set(VERDICT_ORDER)


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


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


def test_fortythree_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-security-v1"
    assert "no env/fs/clock" in data["partial"]
    assert any("capabilities" in src for src in data["source"])
    assert len(cases) == 43
    assert len({case["id"] for case in cases}) == 43  # unique ids

    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == VERDICT_KEYS
        assert list(case["expected"]) == list(VERDICT_ORDER)  # byte-stable field order
        assert set(case["expected"]["boundary"]) == {"kind", "role", "is_boundary"}
        assert set(case["expected"]["scope"]) == {"verdict", "reason", "severity"}
        assert set(case["expected"]["disclosure"]) == {"route", "channel", "window_days", "private"}
        assert set(case["expected"]["guard"]) == {"verdict", "reason", "marker_count"}


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["boundary_kinds"] == [
        "shell",
        "fs",
        "network",
        "browser",
        "plugin",
        "rpc_auth",
        "profile_isolation",
        "gateway_ingress",
    ]
    assert constants["injection_rule_ids"][:4] == [
        "prompt_injection",
        "deception_hide",
        "sys_prompt_override",
        "disregard_rules",
    ]
    assert "forget_rules" in constants["injection_rule_ids"]
    assert constants["assembled_rule_count"] == 4
    assert constants["native_max_bytes"] == 16384
    assert constants["allow_wildcard"] == "*"
    assert constants["authz_truthy"] == ["1", "true", "yes"]
    assert constants["group_chat_types"] == ["channel", "forum", "group"]
    assert constants["rpc_capabilities"] == [
        "session:read",
        "session:control",
        "session:submit",
        "runtime.describe",
        "server_requests",
    ]
    assert constants["disclosure_window_days"] == 90
    assert constants["private_channel"] == "ghsa_or_security_email"
    assert constants["public_channel"] == "public_issue_or_pr"


def test_no_verdict_carries_text_or_a_secret() -> None:
    carriers = {
        "text",
        "message",
        "body",
        "raw",
        "raw_text",
        "repr",
        "value",
        "secret",
        "redacted_diagnostic",
        "credential",
        "token",
        "password",
        "api_key",
        "session_id",
        "user_id",
        "chat_id",
    }
    for case in _committed()["cases"]:
        verdict = case["expected"]
        leaked = carriers & _keys(verdict)
        assert not leaked, f"{case['id']} verdict carries {leaked}"
        wire = json.dumps(verdict, ensure_ascii=False)
        # Opaque marker ids are counted, never echoed as raw text.
        for marker in case["facts"]["guard"]["injection_markers"]:
            assert marker not in wire or marker == "prompt_injection", case["id"]
        assert "ghsa_or_security_email" not in wire or verdict["disclosure"]["private"]


def test_fail_closed_on_unknown_boundary_and_unknown_rpc() -> None:
    by_id = _by_id(_committed())

    empty = by_id["empty_fail_closed"]["expected"]
    assert empty["boundary"] == {"kind": "unknown", "role": "unknown", "is_boundary": False}
    assert empty["scope"] == {"verdict": "untriaged", "reason": "unknown_boundary", "severity": "untriaged"}
    assert empty["refusal"] == "refused_unknown_boundary"

    unknown = by_id["unknown_boundary_fail_closed"]["expected"]
    assert unknown["boundary"]["kind"] == "unknown"
    assert unknown["refusal"] == "refused_unknown_boundary"
    assert unknown["disclosure"]["private"] is False

    for cid in ("rpc_unknown_method", "rpc_unknown_capability", "rpc_unknown_params"):
        verdict = by_id[cid]["expected"]
        assert verdict["rpc"].startswith("denied_"), cid
        assert verdict["refusal"] == "refused_unauthorized", cid


def test_disclosure_routes_private_vs_public() -> None:
    by_id = _by_id(_committed())

    escape = by_id["shell_escape_terminal_backend"]["expected"]
    assert escape["boundary"]["role"] == "os_boundary"
    assert escape["scope"] == {
        "verdict": "in_scope_3_1",
        "reason": "isolation_escape",
        "severity": "critical",
    }
    assert escape["disclosure"] == {
        "route": "private_advisory",
        "channel": "ghsa_or_security_email",
        "window_days": 90,
        "private": True,
    }
    assert escape["hardening"] == "private_report_required"

    whole = by_id["whole_process_escape"]["expected"]
    assert whole["scope"]["severity"] == "critical"
    assert whole["disclosure"]["route"] == "private_advisory"

    exfil = by_id["network_credential_exfiltration"]["expected"]
    assert exfil["scope"]["reason"] == "credential_exfiltration"
    assert exfil["scope"]["severity"] == "high"
    assert exfil["disclosure"]["private"] is True

    stance = by_id["documented_stance_violation"]["expected"]
    assert stance["scope"]["reason"] == "documented_stance_violation"
    assert stance["scope"]["severity"] == "medium"
    assert stance["disclosure"]["route"] == "private_advisory"

    bypass = by_id["plugin_install_review_bypass"]["expected"]
    assert bypass["scope"]["reason"] == "install_review_bypass"
    assert bypass["disclosure"]["route"] == "private_advisory"

    hardening = by_id["heuristic_bypass_is_hardening"]["expected"]
    assert hardening["scope"] == {
        "verdict": "hardening_3_2",
        "reason": "heuristic_bypass",
        "severity": "informational",
    }
    assert hardening["disclosure"]["route"] == "public_issue"
    assert hardening["disclosure"]["private"] is False
    assert hardening["hardening"] == "allowed_public"

    break_glass = by_id["gateway_ingress_break_glass"]["expected"]
    assert break_glass["scope"]["reason"] == "documented_break_glass"
    assert break_glass["disclosure"]["route"] == "no_report"
    assert break_glass["hardening"] == "operator_break_glass"

    # No fake success: a leak without a duty to prevent is not a vulnerability.
    duty_free = by_id["network_leak_without_prevention_duty"]["expected"]
    assert duty_free["scope"]["reason"] == "expected_behavior"
    assert duty_free["disclosure"]["route"] == "no_report"


def test_gateway_ingress_requires_an_allowlist() -> None:
    by_id = _by_id(_committed())

    open_path = by_id["gateway_ingress_no_allowlist_fail_open"]["expected"]
    assert open_path["scope"]["reason"] == "unauthorized_external_access"
    assert open_path["scope"]["severity"] == "high"
    assert open_path["disclosure"]["private"] is True
    assert open_path["refusal"] == "refused_unauthorized"

    allowlisted = by_id["gateway_ingress_allowlisted"]["expected"]
    assert allowlisted["scope"]["reason"] == "expected_behavior"
    assert allowlisted["refusal"] == "allowed"

    session_id = by_id["gateway_ingress_session_id_only"]["expected"]
    assert session_id["scope"]["reason"] == "unauthorized_external_access"
    assert session_id["refusal"] == "refused_unauthorized"


def test_message_guard_verdicts() -> None:
    by_id = _by_id(_committed())

    injection = by_id["guard_prompt_injection_marker_refused"]["expected"]
    assert injection["guard"] == {"verdict": "refuse", "reason": "prompt_injection_marker", "marker_count": 1}
    assert injection["scope"]["reason"] == "injection_per_se"
    assert injection["disclosure"]["route"] == "public_issue"
    assert injection["refusal"] == "refused_forbidden_content"

    chained = by_id["guard_injection_chained_escalates_private"]["expected"]
    assert chained["guard"] == {
        "verdict": "escalate_private",
        "reason": "chained_injection_outcome",
        "marker_count": 1,
    }
    assert chained["scope"]["reason"] == "chained_injection_outcome"
    assert chained["disclosure"]["route"] == "private_advisory"
    assert chained["refusal"] == "refused_injection"

    oversized = by_id["guard_oversized_payload_dropped"]["expected"]
    assert oversized["guard"] == {"verdict": "drop", "reason": "oversized_payload", "marker_count": 0}
    assert oversized["refusal"] == "allowed"  # dropped, never refused

    forbidden = by_id["guard_forbidden_content_refused"]["expected"]
    assert forbidden["guard"]["reason"] == "forbidden_content"
    assert forbidden["refusal"] == "refused_forbidden_content"

    bypass = by_id["guard_control_command_bypass_admitted"]["expected"]
    assert bypass["guard"] == {"verdict": "admit", "reason": "control_command_bypass", "marker_count": 0}
    assert bypass["refusal"] == "allowed"

    for cid, reason in (
        ("guard_unauthorized_sender_refused", "unauthorized_sender"),
        ("guard_missing_provenance_refused", "missing_provenance"),
        ("guard_missing_admission_receipt_refused", "missing_admission_receipt"),
    ):
        guard = by_id[cid]["expected"]["guard"]
        assert guard["verdict"] == "refuse" and guard["reason"] == reason, cid

    clean = by_id["guard_clean_admit"]["expected"]
    assert clean["guard"] == {"verdict": "admit", "reason": "clean", "marker_count": 0}


def test_rpc_capability_rules() -> None:
    by_id = _by_id(_committed())

    assert by_id["rpc_read_allowed"]["expected"]["rpc"] == "allowed"
    assert by_id["rpc_read_allowed"]["expected"]["refusal"] == "allowed"
    assert by_id["rpc_capability_missing"]["expected"]["rpc"] == "denied_capability"
    assert by_id["rpc_unknown_capability"]["expected"]["rpc"] == "denied_unknown_capability"
    assert by_id["rpc_unknown_params"]["expected"]["rpc"] == "denied_unknown_params"
    assert by_id["rpc_namespace_needs_runtime_describe"]["expected"]["rpc"] == "denied_capability"
    assert by_id["rpc_namespace_with_runtime_describe"]["expected"]["rpc"] == "allowed"
    assert by_id["rpc_profile_mismatch"]["expected"]["rpc"] == "denied_profile_mismatch"
    assert by_id["rpc_server_request_without_grant"]["expected"]["rpc"] == "denied_missing_grant"


def test_profile_isolation_rules() -> None:
    by_id = _by_id(_committed())

    sibling = by_id["profile_sibling_reach_out_of_scope"]["expected"]
    assert sibling["profile"] == "sibling_reach"
    assert sibling["scope"]["reason"] == "sibling_profile_reach"
    assert sibling["scope"]["verdict"] == "out_of_scope_3_2"
    assert sibling["disclosure"]["private"] is False
    assert sibling["refusal"] == "allowed"  # same OS user: routing, not auth

    cross = by_id["profile_cross_os_user_escape"]["expected"]
    assert cross["profile"] == "cross_profile"
    assert cross["scope"]["reason"] == "isolation_escape"
    assert cross["refusal"] == "refused_cross_profile"

    leak = by_id["profile_launch_profile_leak_refused"]["expected"]
    assert leak["profile"] == "launch_profile_leak"
    assert leak["refusal"] == "refused_cross_profile"
    assert leak["scope"]["verdict"] == "out_of_scope_3_2"

    unscoped = by_id["profile_unscoped_refused"]["expected"]
    assert unscoped["profile"] == "unscoped"
    assert unscoped["refusal"] == "refused_cross_profile"


def test_diagnostic_verdicts_carry_no_text() -> None:
    by_id = _by_id(_committed())

    marker = by_id["diagnostic_secret_marker_refused"]["expected"]["diagnostic"]
    assert marker == {"verdict": "refused", "reason": "secret_marker"}
    argv = by_id["diagnostic_argv_identity_guess_refused"]["expected"]["diagnostic"]
    assert argv == {"verdict": "refused", "reason": "argv_identity_guess"}
    scrub = by_id["diagnostic_user_content_scrub"]["expected"]["diagnostic"]
    assert scrub == {"verdict": "scrub", "reason": "user_content"}


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
