"""Python-side freshness guard for the native turn-level compaction fixtures.

Re-runs the pinned pure helpers (imported from ``agent.turn_context`` and
``agent.turn_context_compaction``) plus the two inlined orchestration trees in
``gen_context_compaction_fixtures`` over every recorded injected-fact bundle and
checks the outputs still match ``migration/fixtures/context_compaction.json``.
The Rust replay is ``rust/hermes_core/tests/context_compaction_parity.rs``.

This is a freshness check only — it builds no native crate and makes no LLM
call. No real user home, config, network, clock or filesystem state is read.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_context_compaction_fixtures import CASES, expected

FIXTURE = _HERE / "fixtures" / "context_compaction.json"

_EXPECTED_KEYS = {
    "preflight_verdict",
    "pass_verdict",
    "blocked_compress_reason",
    "codex_native_auto_compaction",
    "refund_api_call",
    "should_idle_compact",
    "should_run_preflight_estimate",
    "compression_made_progress",
    "compression_warrants_another_preflight_pass",
    "overflow_warn_decision",
}


def test_context_compaction_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert set(case["expected"]) == _EXPECTED_KEYS, name
        assert case["expected"] == expected(source["facts"]), name

        # Preflight verdicts carry a stable branch tag and an optional reason.
        verdict = case["expected"]["preflight_verdict"]
        assert set(verdict) == {"kind", "reason"}, name
        assert verdict["reason"] is None or isinstance(verdict["reason"], str), name
        assert case["expected"]["pass_verdict"] in {
            "LockDeferred",
            "NoProgress",
            "Compressed",
            "InsufficientProgress",
            "ShouldCompress",
        }, name
        assert case["expected"]["overflow_warn_decision"] in {"Clear", "NoClear"}, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """No paths, prompts, clock or engine objects leak into the fixture."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    bundle_keys = {"blocked", "idle", "overflow", "pass"}
    for case in cases:
        facts = case["facts"]
        assert set(facts) == {
            "compression_enabled",
            "review_fork_first_request_pending",
            "message_count",
            "protect_first_n",
            "protect_last_n",
            "threshold_tokens",
            "rough_tokens",
            "preflight_tokens",
            "request_pressure_anchored",
            "defer_to_real_usage",
            "api_mode",
            "codex_app_server_auto_compaction",
            "cooldown_active",
            "cooldown_remaining_seconds",
            "should_compress",
            "grown_window",
            "should_compress_after_growth",
            "api_call_count",
        } | bundle_keys, case["name"]
        for key in bundle_keys:
            assert isinstance(facts[key], dict), case["name"]
            for value in facts[key].values():
                assert value is None or isinstance(value, (bool, int, float, str, list)), case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
