"""Freshness guard for the slash discovery/execution fixture.

Importing the generator re-runs its ast contract check against the pinned Python sources; this
module then recomputes every recorded verdict from its injected facts with the stdlib mirror and
fails if the committed fixture bytes drift. The Rust replay is
``rust/hermes_backend/tests/gateway_slash_exec_parity.rs``. Freshness only — no crate build,
filesystem walk, environment read, clock or network.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_slash_exec_fixtures import (
    ALWAYS_ALLOWED_FOR_USERS,
    COMPLETION_LIMIT,
    DISCOVERY_KEYS,
    ENV_KEYS,
    ENV_VERDICT_KEYS,
    EXEC_TIMEOUT_S,
    EXECUTION_KEYS,
    FACT_KEYS,
    FORCE_ENV_PREFIX,
    PLAIN_MID_TURN,
    REVIEWED_CONTROL,
    REVIEWED_READ,
    SCHEMA,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_slash_exec.json"

_REFUSALS = frozenset(
    {
        "invalid_params", "permission_denied", "profile_mismatch", "unsupported_command",
        "busy", "cwd_unavailable",
    }
)


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-slash-exec-v1"
    assert data["reviewed_read"] == list(REVIEWED_READ)
    assert data["reviewed_control"] == list(REVIEWED_CONTROL)
    assert data["always_allowed_for_users"] == list(ALWAYS_ALLOWED_FOR_USERS)
    assert data["plain_mid_turn"] == list(PLAIN_MID_TURN)
    assert data["exec_timeout_s"] == EXEC_TIMEOUT_S == 30
    assert data["completion_limit"] == COMPLETION_LIMIT == 30
    assert data["force_env_prefix"] == FORCE_ENV_PREFIX == "_HERMES_FORCE_"
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("gateway/session_discovery.py::")


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 40 <= len(recorded) <= 60
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["input"]["discovery"]) == DISCOVERY_KEYS, name
        assert tuple(case["input"]["execution"]) == EXECUTION_KEYS, name
        assert tuple(case["input"]["env"]) == ENV_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        assert tuple(case["expected"]["exec_env"]) == ENV_VERDICT_KEYS, name


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_refusals_fail_closed_and_never_fall_back() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for name, expected in by_name.items():
        execution = expected["execution"]
        refused = execution["refusal"] != "none"
        assert execution["fail_closed"] is refused, name
        assert expected["fail_closed"] is (refused or expected["discovery"]["refusal"] != "none"), name
        if refused:
            assert execution["refusal"] in _REFUSALS, name
            assert execution["result_type"] == "", name
            assert execution["skill"] is None and execution["runner"] is None, name
            assert "legacy" not in execution["detail"], name
        else:
            assert execution["route"] in {"local_exec", "skill", "runner_exec"}, name
            assert execution["result_type"] != "", name

    assert by_name["exec_title_query_needs_control"]["execution"]["detail"] == "capability:session:control"
    assert by_name["exec_skill_without_submit_capability"]["execution"]["detail"] == "capability:session:submit"
    assert by_name["exec_client_local_command_refusal_hint"]["execution"]["detail"].startswith(
        "Start in a fresh worktree"
    )
    assert by_name["exec_help_alias_local_read"]["execution"]["alias_used"] is True
    assert by_name["exec_quick_alias_to_skill_merges_args"]["execution"]["arg"] == "explain"
    assert by_name["exec_quick_exec_runs_in_runner_env"]["execution"]["runner"]["kind"] == "exec"


def test_capability_profile_and_busy_gates() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    for name in (
        "discovery_profile_actor_mismatch", "discovery_capability_missing",
        "discovery_invalid_params", "discovery_missing_session_refused",
        "discovery_foreign_profile_refused", "exec_caller_supplied_source_refused",
        "exec_unregistered_source_refused", "exec_profile_mismatch_refused",
        "exec_missing_read_capability_refused", "exec_dispatch_name_with_arg_invalid",
        "exec_empty_command_invalid", "exec_invalid_params_refused",
    ):
        assert by_name[name]["fail_closed"] is True, name
    assert by_name["exec_whoami_mid_turn_idle_only_busy"]["execution"]["busy_rejected"] is True
    assert by_name["exec_drain_rejects_plain_read"]["execution"]["detail"] == "drain"
    assert by_name["exec_status_mid_turn_plain_allowed"]["execution"]["route"] == "local_exec"
    assert by_name["discovery_own_named_profile_accepted"]["discovery"]["allowed"] is True


def test_extensions_flow_through_discovery_even_when_desktop_unavailable() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    catalog = by_name["catalog_quick_plugin_skill_bundle_extensions_flow"]["catalog"]
    rows = {row["name"]: row for row in catalog["rows"]}
    assert rows["/ship-it"]["extension"] is True
    assert rows["/ship-it"]["discoverable"] is True
    assert rows["/ship-it"]["desktop"] == "exec"
    assert rows["/pdf"]["extension"] is True and rows["/pdf"]["discoverable"] is True
    assert "/ship-it" in by_name["catalog_quick_plugin_skill_bundle_extensions_flow"]["discovery"]["suggestions"]
    collisions = {
        row["name"] for row in by_name["catalog_plugin_collision_skipped"]["catalog"]["rows"]
    }
    assert "/status" in collisions and "/zeta" in collisions
    assert by_name["catalog_plugin_collision_skipped"]["catalog"]["plugin_commands"].keys() >= {
        "status", "zeta"
    }


def test_sanitized_exec_env_is_deterministic() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    env = by_name["exec_env_scrubs_secrets_and_unwraps_trusted_force"]["exec_env"]
    kept = {entry["key"]: entry["value"] for entry in env["kept"]}
    assert kept == {"PATH": "/usr/bin", "TEAM_VAR": "safe"}
    assert env["dropped"] == sorted(env["dropped"])
    assert not any(key.startswith(FORCE_ENV_PREFIX) for key in kept)
    assert env["timeout_s"] == EXEC_TIMEOUT_S
    assert env["redact_output"] is True and env["own_process_group"] is True
    base = by_name["exec_env_base_force_never_unwraps"]["exec_env"]
    assert base["kept"] == []
    assert "_HERMES_FORCE_TEAM_VAR" in base["dropped"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
