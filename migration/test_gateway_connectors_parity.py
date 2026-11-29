"""Freshness guard for the gateway connectors fixtures.

Re-reads the pinned allowlists from the real Python sources with :mod:`ast`,
recomputes every recorded verdict from its injected facts with the stdlib
mirror in :mod:`gen_gateway_connectors_fixtures`, and fails if the committed
fixture bytes drift. No service, config, env or socket is imported.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_connectors_fixtures import (
    ALIAS_PATTERN,
    CONNECTOR_ACTIONS,
    CONNECTOR_BATCH_SENTINEL,
    CONNECTOR_NAME_PATTERN,
    CONNECTOR_NAME_PREFIX,
    CONNECTOR_RETURN_TARGETS,
    CONNECTOR_RPC_METHODS,
    CONNECTION_STATUSES,
    ENV_SHAPE_PATTERN,
    ERROR_INVALID_ANSWER,
    ERROR_INVALID_PARAMS,
    ERROR_UNKNOWN_OPERATION,
    KINDS,
    MCP_ACTIONS,
    MODULE,
    OPERATION_DEADLINE_SECONDS,
    REISSUE_REASONS,
    REDACT_EXACT_KEYS,
    RESOLVED_STATES,
    TARGET_STATE,
    ACTOR,
    SETTLE_REASON,
    TRANSITIONS,
    WATCH_INTERVAL_SECONDS,
    build,
    discovery_mirror,
    frame_mirror,
    name_mirror,
    ownership_mirror,
    redaction_mirror,
    transition_mirror,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_connectors.json"
FAMILIES = {
    "discovery_cases": discovery_mirror,
    "transition_cases": transition_mirror,
    "frame_cases": frame_mirror,
    "ownership_cases": ownership_mirror,
    "name_cases": name_mirror,
    "redaction_cases": redaction_mirror,
}
EXPECTED_COUNTS = {
    "discovery_cases": 8,
    "transition_cases": 9,
    "frame_cases": 11,
    "ownership_cases": 8,
    "name_cases": 8,
    "redaction_cases": 8,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_sources() -> None:
    schema = _load()["schema"]
    assert schema["module"] == MODULE == "gateway_connectors"
    assert schema["connector_name_prefix"] == CONNECTOR_NAME_PREFIX == "connectors__"
    assert schema["connector_batch_sentinel"] == CONNECTOR_BATCH_SENTINEL == "connectors__execute"
    assert schema["connector_name_pattern"] == CONNECTOR_NAME_PATTERN
    assert schema["alias_pattern"] == ALIAS_PATTERN
    assert schema["env_shape_pattern"] == ENV_SHAPE_PATTERN
    assert schema["target_states"] == list(TARGET_STATE.values())
    assert schema["actors"] == list(ACTOR.values())
    assert schema["settle_reasons"] == list(SETTLE_REASON.values())
    assert schema["kinds"] == list(KINDS)
    assert schema["resolved_states"] == list(RESOLVED_STATES)
    assert schema["connector_actions"] == list(CONNECTOR_ACTIONS)
    assert schema["mcp_actions"] == list(MCP_ACTIONS)
    assert schema["connection_statuses"] == list(CONNECTION_STATUSES)
    assert schema["connector_return_targets"] == list(CONNECTOR_RETURN_TARGETS)
    assert schema["redact_exact_keys"] == list(REDACT_EXACT_KEYS)
    assert schema["connector_rpc_methods"] == list(CONNECTOR_RPC_METHODS)
    assert schema["account_creates_guest"] == {"status": False, "connect": True}
    assert schema["reissue_reasons"] == list(REISSUE_REASONS)
    assert schema["operation_deadline_seconds"] == OPERATION_DEADLINE_SECONDS == 600
    assert schema["watch_interval_seconds"] == WATCH_INTERVAL_SECONDS == 5
    assert schema["error_codes"] == {
        "invalid_params": ERROR_INVALID_PARAMS,
        "not_owner": 4001,
        "invalid_answer": ERROR_INVALID_ANSWER,
        "unknown_operation": ERROR_UNKNOWN_OPERATION,
        "connectors_unavailable": 4031,
        "unsupported_runtime": 5033,
        "request_failed": 5034,
    }
    assert ("connector", "failed") in TRANSITIONS
    assert TRANSITIONS[("connector", "initiated")]["connected"] == "backend_watcher"


def test_case_counts_and_unique_names() -> None:
    doc = _load()
    assert set(doc) == {"schema", *FAMILIES}
    for family, count in EXPECTED_COUNTS.items():
        cases = doc[family]
        assert len(cases) == count, family
        assert len({case["name"] for case in cases}) == count, family


def test_every_case_recomputes_from_injected_facts() -> None:
    doc = _load()
    for family, mirror in FAMILIES.items():
        for case in doc[family]:
            assert mirror(case["input"]) == case["expected"], (family, case["name"])


def test_fail_closed_cases_are_recorded() -> None:
    """The refusal paths must stay in the fixture so Rust cannot regress silently."""
    doc = _load()
    discovery = {case["name"]: case for case in doc["discovery_cases"]}
    assert discovery["surface_gate_closed"]["expected"]["code"] == 4031
    assert discovery["unknown_status_refused"]["expected"]["code"] == 5034
    assert discovery["unknown_status_refused"]["expected"]["connectors"] == []
    assert discovery["connected_without_status_defaults_active"]["expected"]["connectors"][0][
        "credential_status"
    ] == "active"
    frame = {case["name"]: case for case in doc["frame_cases"]}
    assert frame["respond_foreign_op_refused"]["expected"]["reason"] == "foreign_operation"
    assert frame["update_foreign_op_ignored"]["expected"]["reason"] == "foreign_operation"
    assert frame["update_stale_seq_ignored"]["expected"]["reason"] == "stale_frame"
    assert frame["update_after_settled_ignored"]["expected"]["reason"] == "settled"
    ownership = {case["name"]: case for case in doc["ownership_cases"]}
    assert ownership["unbound_profile_refused"]["expected"]["reason"] == "unbound_profile"
    assert ownership["foreign_profile_refused"]["expected"]["code"] == 4001
    assert ownership["foreign_profile_refused"]["expected"]["bound_profile_key"] == ""
    assert ownership["compute_host_refused"]["expected"]["reason"] == "unsupported_runtime"


def test_no_verdict_carries_a_secret_value() -> None:
    """Every redaction decision is (key, action) only; a value is never recorded."""
    doc = _load()
    for case in doc["redaction_cases"]:
        for decision in case["expected"]["decisions"]:
            assert set(decision) == {"key", "action"}
        for key in case["input"]["fields"]:
            assert set(key) == {"key", "is_bool", "has_secret_keyword"}
