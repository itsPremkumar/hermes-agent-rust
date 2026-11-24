"""Python-side freshness guard for the native dead-connection fixtures.

Re-runs the three REAL helpers (``_socket_is_dead``, ``_count_dead_pool_sockets`` and
``cleanup_dead_connections``, imported from the real source by the generator) over every recorded
literal case and checks the verdicts still match ``migration/fixtures/dead_connections.json``. A
change to any Python body, its log strings or the injected-boundary call shape fails this guard
until the fixture is regenerated.

The side-effecting boundaries are recording fakes; no socket, clock, env, filesystem, network,
config, agent method, logger or LLM is read. The Rust replay is
``rust/hermes_core/tests/dead_connections_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_dead_connections_fixtures import (  # noqa: E402
    CASES,
    COUNT_CASES,
    SOCKET_OUTCOMES,
    _expected,
    _expected_count,
    _expected_socket,
    _real_module,
)

FIXTURE = _HERE / "fixtures" / "dead_connections.json"

FACT_KEYS = {
    "has_primary",
    "has_request_client",
    "request_is_primary",
    "primary_probe",
    "request_probe",
    "primary_cleanup_raises",
    "request_cleanup_raises",
}
VERDICT_KEYS = {
    "clients",
    "probe_errors",
    "total_dead",
    "labels",
    "warning_logged",
    "cleanups",
    "cleanup_errors",
    "returned",
}
LABELS = {"primary", "request"}


def _payload() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_dead_connections_fixture_matches_python_source() -> None:
    payload = _payload()
    cases = payload["cases"]
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [source["name"] for source in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == _expected(source["facts"]), name

    assert payload["socket_matrix"] == [
        _expected_socket(outcome) for outcome in SOCKET_OUTCOMES
    ]
    assert payload["count_matrix"] == [
        _expected_count(sockets) for sockets in COUNT_CASES
    ]


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no live objects, paths or secrets."""
    payload = _payload()
    assert set(payload) == {"socket_matrix", "count_matrix", "cases"}

    for row in payload["socket_matrix"]:
        assert set(row) == {"outcome", "dead"}
        assert row["outcome"] in SOCKET_OUTCOMES
        assert isinstance(row["dead"], bool)

    for row in payload["count_matrix"]:
        assert set(row) == {"sockets", "count"}
        assert all(sock in SOCKET_OUTCOMES for sock in row["sockets"])
        assert isinstance(row["count"], int)

    for case in payload["cases"]:
        assert isinstance(case["name"], str), case["name"]
        facts = case["facts"]
        assert set(facts) == FACT_KEYS, case["name"]
        for key in (
            "has_primary",
            "has_request_client",
            "request_is_primary",
            "primary_cleanup_raises",
            "request_cleanup_raises",
        ):
            assert isinstance(facts[key], bool), (case["name"], key)
        for key in ("primary_probe", "request_probe"):
            probe = facts[key]
            assert probe["type"] in {"sockets", "raised"}, (case["name"], key)
            if probe["type"] == "sockets":
                assert set(probe) == {"type", "sockets"}, (case["name"], key)
                assert all(sock in SOCKET_OUTCOMES for sock in probe["sockets"])
            else:
                assert set(probe) == {"type"}, (case["name"], key)
        # A cached request client cannot be identical to a missing primary client.
        assert not (facts["request_is_primary"] and not facts["has_primary"]), case["name"]

        verdict = case["expected"]
        assert set(verdict) == VERDICT_KEYS, case["name"]
        for key in ("clients", "probe_errors", "cleanups", "cleanup_errors"):
            assert all(label in LABELS for label in verdict[key]), (case["name"], key)
        assert isinstance(verdict["total_dead"], int), case["name"]
        assert isinstance(verdict["labels"], str), case["name"]
        assert isinstance(verdict["warning_logged"], bool), case["name"]
        assert isinstance(verdict["returned"], bool), case["name"]
        assert verdict["warning_logged"] is bool(verdict["total_dead"]), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The pivotal rules of all three real helpers keep their recorded behaviour."""
    assert hasattr(_real_module, "_socket_is_dead")
    assert hasattr(_real_module, "_count_dead_pool_sockets")
    assert hasattr(_real_module, "cleanup_dead_connections")

    matrix = {row["outcome"]: row["dead"] for row in _payload()["socket_matrix"]}
    # :16-22 — EOF and plain OSError are dead; data and BlockingIOError are healthy.
    assert matrix == {"eof": True, "data": False, "would_block": False, "error": True}

    counts = {
        tuple(row["sockets"]): row["count"] for row in _payload()["count_matrix"]
    }
    assert counts[()] == 0
    assert counts[("eof", "data", "error", "would_block", "eof")] == 3

    by_name = {case["name"]: case["expected"] for case in _payload()["cases"]}
    # :52-58 — no clients or an identical cached client produce the right sweep.
    assert by_name["no_clients"]["clients"] == []
    assert by_name["request_is_primary_skipped"]["clients"] == ["primary"]
    # :60-70 — one client's probe error never skips the other.
    assert by_name["primary_probe_raises_request_dead"]["probe_errors"] == ["primary"]
    assert by_name["primary_probe_raises_request_dead"]["cleanups"] == ["request"]
    assert by_name["both_probes_raise"]["returned"] is False
    # :74-80 — the warning aggregates both pools with the exact ", " join.
    assert by_name["both_dead"]["labels"] == "primary, request"
    assert by_name["both_dead"]["total_dead"] == 2
    # :82-93 — a raising cleanup hook is logged but the sweep still returns True.
    assert by_name["cleanup_both_raise"]["cleanup_errors"] == ["primary", "request"]
    assert by_name["cleanup_both_raise"]["returned"] is True
