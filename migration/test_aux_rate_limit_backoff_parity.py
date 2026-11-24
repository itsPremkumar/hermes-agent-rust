"""Python-side freshness guard for the native auxiliary rate-limit fixtures.

Re-runs every recorded scenario against the pinned Python
``agent.auxiliary_rate_limit_backoff`` helpers on every invocation and checks
the committed fixture still matches. The generator patches only the clock/RNG
jitter of ``retry_utils.jittered_backoff`` and drives the real ladder with
in-memory fakes, so a fresh run is byte-stable. The Rust replay lives in
``rust/hermes_core/tests/aux_rate_limit_backoff_parity.rs``.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))

FIXTURE = _HERE / "fixtures" / "aux_rate_limit_backoff.json"

# Exact allowlist of every injected fact recorded in a case. Keep in sync with
# `FACT_KEYS` in gen_aux_rate_limit_backoff_fixtures.py; the shape test below
# rejects both missing and extra keys on every case.
FACT_KEYS = {
    "provider_retry_after",
    "botocore_response_dict",
    "botocore_headers_retry_after",
    "attempt",
    "route_task",
    "route_tag",
    "call_succeeded",
    "accepts",
    "same_key_retry",
    "response_label",
    "failure_error_label",
}

VERDICT_KEYS = {"label", "retry_after", "wait", "steps", "outcome", "same_key_retry"}


def _fresh_bytes(target: Path) -> str:
    code = (
        "import sys,pathlib;sys.path.insert(0," + repr(str(_HERE)) + ");"
        "import gen_aux_rate_limit_backoff_fixtures as g;"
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


def test_aux_rate_limit_backoff_fixture_matches_python_source(tmp_path: Path) -> None:
    target = tmp_path / "aux_rate_limit_backoff.json"
    assert _fresh_bytes(target) == FIXTURE.read_text(encoding="utf-8")


def test_aux_rate_limit_backoff_fixture_shape() -> None:
    import json

    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names)
    for case in cases:
        assert set(case) == {"name", "facts", "expected"}
        assert set(case["facts"]) == FACT_KEYS, case["name"]
        verdict = case["expected"]["verdict"]
        assert set(verdict) == VERDICT_KEYS, case["name"]
        assert set(verdict["outcome"]) == {"kind", "response"} or set(
            verdict["outcome"]
        ) == {"kind", "error"}, case["name"]
        assert verdict["outcome"]["kind"] in {"response", "failure", "raised"}
        assert all(set(step) <= {"kind", "seconds"} for step in verdict["steps"])
        assert all(step["kind"] in {"wait", "call"} for step in verdict["steps"])
        assert isinstance(verdict["same_key_retry"], bool)

    outcomes = {case["expected"]["verdict"]["outcome"]["kind"] for case in cases}
    assert outcomes == {"response", "failure", "raised"}
    assert any(not case["expected"]["verdict"]["steps"] for case in cases)
    assert any(case["facts"]["botocore_response_dict"] for case in cases)
    assert any(case["facts"]["provider_retry_after"] is None for case in cases)
    assert any(case["expected"]["verdict"]["wait"] is None for case in cases)
    assert any(case["expected"]["verdict"]["label"] != "call" for case in cases)


def test_generator_allowlist_matches_freshness_allowlist() -> None:
    import gen_aux_rate_limit_backoff_fixtures as generator

    assert set(generator.FACT_KEYS) == FACT_KEYS
