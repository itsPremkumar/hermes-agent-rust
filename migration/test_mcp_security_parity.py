"""Freshness guard for the F8 MCP server security/trust contract fixture.

Re-derives every case from the real helpers in ``hermes_cli.mcp_security`` via
``gen_mcp_security_fixtures`` and compares them with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/mcp_security_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_mcp_security_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "mcp_security.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_four_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-mcp-security-v1"
    assert "no subprocess" in data["partial"]
    assert data["source"].startswith("hermes_cli.mcp_security::validate_mcp_server_entry")
    assert len(cases) == 24
    assert len({case["id"] for case in cases}) == 24


def test_verdict_vocabulary_is_the_real_warning_categories() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # Allow = Python's empty warning list; deny = one warning category.
    assert by_id["clean_npx"]["expected_trust"] == []
    assert by_id["bash_network_egress"]["expected_trust"] == ["network_egress"]
    assert by_id["bash_exfiltration"]["expected_trust"] == ["network_egress_exfiltration"]
    assert by_id["bash_ssh_persistence"]["expected_trust"] == ["os_persistence"]
    assert by_id["ioc_in_command"]["expected_trust"] == ["known_ioc"]

    # IOC short-circuits before the shell checks: trust denies, command is clean.
    assert by_id["ioc_in_args_short_circuits"]["expected_trust"] == ["known_ioc"]
    assert by_id["ioc_in_args_short_circuits"]["expected_command"] == []

    # Two independent warning shapes can co-occur, in Python's emit order.
    assert by_id["bash_egress_and_persistence"]["expected_trust"] == [
        "network_egress",
        "os_persistence",
    ]

    # There is no "ask" state in this module: only the five categories above.
    seen = {v for case in _committed()["cases"] for v in case["expected_trust"]}
    assert seen <= {
        "trusted",
        "known_ioc",
        "network_egress",
        "network_egress_exfiltration",
        "os_persistence",
    }
    assert "ask" not in seen


def test_wrapper_peeling_and_env_policy_are_covered() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}

    # Exec wrappers peel to the shell; the operand is not treated as a command.
    for wrapped in (
        "env_wrapper_egress",
        "sudo_wrapper_persistence",
        "timeout_wrapper_egress",
        "nice_wrapper_egress",
        "ionice_wrapper_egress",
        "chrt_wrapper_egress",
        "taskset_wrapper_egress",
        "env_split_string_egress",
    ):
        assert by_id[wrapped]["expected_trust"], wrapped

    assert by_id["wrapper_operand_not_shell"]["expected_trust"] == []
    assert by_id["env_assignment_before_shell"]["expected_env"]["assignment_keys"] == ["X"]
    assert by_id["env_var_references"]["expected_env"]["has_var_refs"] is True
    assert by_id["ioc_in_env_value"]["expected_env"]["verdict"] == "known_ioc"


def test_no_secret_values_or_raw_ioc_strings_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "AAAAC3NzaC1lZDI1NTE5AAAAICBoh1oDC4DnsO1m5mJ4yfEKrQebaFh",
        "60.165.167.",
        "118.182.244.156",
        "61.178.123.196",
        "indicator-of-compromise ('",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
