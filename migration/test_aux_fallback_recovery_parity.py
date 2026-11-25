"""Python-side freshness guard for the native auxiliary fallback-recovery fixtures.

Re-runs every recorded scenario against the pinned Python
``agent.auxiliary_fallback_recovery`` / ``agent.auxiliary_client`` /
``agent.auxiliary_error_policy`` helpers on every invocation and checks the
committed fixture still matches. The generator executes only pure leaves and
injects the ladder's rejected-field bits and send results, so a fresh run is
byte-stable. No set-derived values are recorded; if one is added it must be
sorted before writing so the fixture stays deterministic. The Rust replay lives
in ``rust/hermes_core/tests/aux_fallback_recovery_parity.rs``.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))

FIXTURE = _HERE / "fixtures" / "aux_fallback_recovery.json"

# Exact allowlists of the injected facts in each fixture group. Keep in sync
# with the constants in gen_aux_fallback_recovery_fixtures.py; the shape test
# rejects both missing and extra keys on every case.
FAILURE_KEYS = {
    "reason",
    "retryable",
    "should_fallback",
    "should_rotate_credential",
    "rejects_parameter",
    "interrupted",
    "transport_connection",
    "statusless_structured",
    "hook_declines_fallback",
    "route_rejects_model",
    "quota_exhausted",
}
SEND_KEYS = {"ok", "response", "failure", "rung_matches"}
SEND_FACT_KEYS = {"kwargs", "sends"}
STRIP_FACT_KEYS = {"kwargs", "strip"}
REAPPLY_FACT_KEYS = {"kwargs", "repairs"}
GROUP_KEYS = {"classification", "reapply_repairs", "send_decision", "strips"}
REPAIR_NAMES = {
    "temperature",
    "structured_output_format",
    "reasoning_floor",
    "reasoning_fields",
    "max_tokens",
}
VERDICTS = {"first_success", "recovered", "exhausted", "reraised"}


def _fresh_bytes(target: Path) -> str:
    code = (
        "import sys,pathlib;sys.path.insert(0," + repr(str(_HERE)) + ");"
        "import gen_aux_fallback_recovery_fixtures as g;"
        "g.OUT=pathlib.Path(sys.argv[1]);g.main()"
    )
    env = dict(os.environ, PYTHONIOENCODING="utf-8")
    proc = subprocess.run(
        [sys.executable, "-c", code, str(target)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        env=env,
        cwd=str(_HERE.parent),
        check=False,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    return target.read_text(encoding="utf-8")


def test_aux_fallback_recovery_fixture_matches_python_source(tmp_path: Path) -> None:
    target = tmp_path / "aux_fallback_recovery.json"
    assert _fresh_bytes(target) == FIXTURE.read_text(encoding="utf-8")


def test_aux_fallback_recovery_fixture_shape() -> None:
    import json

    groups = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert set(groups) == GROUP_KEYS
    cases = [case for group in groups.values() for case in group]
    assert 15 <= len(cases) <= 25
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)

    for case in groups["classification"]:
        assert set(case) == {"name", "facts", "expected"}
        assert set(case["facts"]) == FAILURE_KEYS, case["name"]
        assert set(case["expected"]) == {
            "resend_cannot_help",
            "fallback_label",
            "ladder_accepts",
            "param_rung_accepts",
        }, case["name"]

    for case in groups["reapply_repairs"]:
        assert set(case) == {"name", "facts", "expected"}
        assert set(case["facts"]) == REAPPLY_FACT_KEYS, case["name"]
        assert set(case["expected"]) == {"kwargs"}, case["name"]
        assert set(case["facts"]["repairs"]) <= REPAIR_NAMES, case["name"]

    for case in groups["send_decision"]:
        assert set(case) == {"name", "facts", "expected"}
        assert set(case["facts"]) == SEND_FACT_KEYS, case["name"]
        assert set(case["expected"]) == {
            "verdict",
            "response",
            "kwargs",
            "repairs",
            "failure_reason",
            "attempts",
        }, case["name"]
        assert case["expected"]["verdict"] in VERDICTS, case["name"]
        assert set(case["facts"]["sends"][0]) == SEND_KEYS, case["name"]
        for send in case["facts"]["sends"]:
            assert set(send) == SEND_KEYS, case["name"]
            assert len(send["rung_matches"]) in (0, 5), case["name"]
            if send["failure"] is not None:
                assert set(send["failure"]) == FAILURE_KEYS, case["name"]
        assert set(case["expected"]["repairs"]) <= REPAIR_NAMES, case["name"]

    for case in groups["strips"]:
        assert set(case) == {"name", "facts", "expected"}
        assert set(case["facts"]) == STRIP_FACT_KEYS, case["name"]
        assert case["facts"]["strip"] in REPAIR_NAMES, case["name"]
        assert set(case["expected"]) == {"changed", "kwargs"}, case["name"]

    words = {case["expected"]["verdict"] for case in groups["send_decision"]}
    assert words == VERDICTS


def test_generator_allowlists_match_freshness_allowlists() -> None:
    import gen_aux_fallback_recovery_fixtures as generator

    assert generator.FAILURE_KEYS == FAILURE_KEYS
    assert generator.SEND_KEYS == SEND_KEYS
    assert generator.SEND_FACT_KEYS == SEND_FACT_KEYS
    assert generator.STRIP_FACT_KEYS == STRIP_FACT_KEYS
    assert generator.REAPPLY_FACT_KEYS == REAPPLY_FACT_KEYS
    assert set(generator.REPAIR_NAMES) == REPAIR_NAMES
