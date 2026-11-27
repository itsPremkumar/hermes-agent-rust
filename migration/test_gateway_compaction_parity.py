"""Python-side freshness guard for the native ``gateway_compaction`` fixtures.

Re-runs every recorded compaction/checkpoint scenario through the AST-asserted
Python mirror on each invocation -- including source-shape assertions against the
real context_compressor / window / coordination / store files -- and checks the
committed fixture still matches. The Rust replay lives in
``rust/hermes_backend/tests/gateway_compaction_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_compaction_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_compaction.json"


def _load() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _recompute(case: dict):
    kind, facts = case["kind"], case["facts"]
    if kind == "threshold":
        return gen.mirror_trigger(facts)
    if kind == "usage":
        return gen.mirror_usage(facts)
    if kind == "need":
        return gen.mirror_need(facts)
    if kind == "prefix":
        return gen.mirror_prefix(facts)
    if kind == "checkpoint":
        return gen.mirror_drop_checkpoints(facts)
    if kind == "watermark":
        return gen.mirror_watermark(facts)
    if kind == "chain":
        return gen.walk_chain(facts)
    if kind == "lease":
        return gen.mirror_lock(facts)
    if kind == "cache":
        return gen.mirror_cache(facts)
    raise AssertionError(f"unknown case kind {kind}")


def test_fixture_matches_pinned_sources() -> None:
    cases = _load()
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {
        "threshold": 8,
        "usage": 5,
        "need": 6,
        "prefix": 7,
        "checkpoint": 6,
        "watermark": 5,
        "chain": 4,
        "lease": 13,
        "cache": 7,
    }, counts

    # build_cases() calls assert_source_shapes(): drift in any pinned source fails
    # this test even before the fixture bytes are compared.
    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 61
    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)
    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python shapes; re-run "
            f"gen_gateway_compaction_fixtures.py and commit the refreshed fixture"
        )


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load():
        assert _recompute(case) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert gen.build_cases() == _load()


def test_pinned_constants() -> None:
    assert gen.DEFAULT_THRESHOLD_PERCENT == 0.50
    assert gen.DEFAULT_PROTECT_FIRST_N == 3
    assert gen.DEFAULT_PROTECT_LAST_N == 20
    assert gen.MINIMUM_CONTEXT_LENGTH == 64_000
    assert gen.SMALL_CTX_WINDOW_LIMIT == 512_000
    assert gen.SMALL_CTX_THRESHOLD_PERCENT == 0.75
    assert gen.MIN_CTX_TRIGGER_RATIO == 0.85
    assert gen.TAIL_MAX_CONTEXT_FRACTION == 0.20
    assert gen.ANTI_THRASH_RECOVERY_SECONDS == 300.0
    assert gen.COMPRESSION_LOCK_TTL_SECONDS == 300.0
    assert gen.CHAIN_CAP == 1000
    assert gen.CHECKPOINT_TYPE == "compaction"


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
