"""Python-side freshness guard for the native usage-cache fixtures.

Re-runs the real pinned helpers from ``agent/account_usage_cache.py`` over each recorded literal
case and checks every pure decision still matches ``migration/fixtures/account_usage_cache.json``.
The Rust replay is ``rust/hermes_core/tests/account_usage_cache_parity.rs``.

The helpers are imported and *executed* with injected literal facts: the four process-global
maps/sets, the two clocks, the home key, the provider registry, the Codex principal decoder and
thread creation are replaced by deterministic fakes in ``gen_account_usage_cache_fixtures.py``.
A change to the real source, to the fakes or to the injected facts fails this guard until the
fixture is regenerated. Freshness only — no crate build, no real home/config/clock/network/Filesystem
write, no LLM and no real secret.
"""

from __future__ import annotations

import json
import sys
import time
from pathlib import Path
from unittest.mock import patch

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import account_usage_cache as auc  # noqa: E402 — real, pinned source
from gen_account_usage_cache_fixtures import (  # noqa: E402
    CASES,
    HK,
    _expected,
    _real_snapshot,
)

FIXTURE = _HERE / "fixtures" / "account_usage_cache.json"

# Every fact recorded per case. Keep in sync with `case()` in the generator — a new or removed
# fact must be added/removed here too (the cases assert an exact key set, not a subset).
FACT_SHAPE = {
    "home_key", "provider", "identity_id", "base_url", "monotonic", "now", "started_monotonic",
    "snapshot_present", "snapshot_has_windows", "snapshot_identity", "snapshot_tag", "fetched_at",
    "fetched_at_valid", "started_map", "snapshots", "inflight", "last_try", "usage_fetchers",
    "profile_present", "fetch_overridden", "token", "entry_id", "codex_principal", "providers",
    "requests",
}
EXPECTED_SHAPE = {
    "key", "has_account_usage", "identity_id_for", "remember", "cached", "stale", "claim",
    "release", "refresh_providers", "refresh_entries",
}


def test_account_usage_cache_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        inp = source["input"]
        assert case["input"] == inp, name
        assert case["expected"] == _expected(inp), name
        # Direct re-derivation through the real staleness helper on the recorded facts with a
        # freshly patched wall clock (no ambient clock read).
        with patch.object(time, "time", side_effect=lambda: float(inp["now"])):
            assert case["expected"]["stale"] == auc.snapshot_is_stale(_real_snapshot(inp)), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every row is a closed injected-fact dict — no paths, clocks, env reads or live objects."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        assert isinstance(name, str), name
        assert set(case["input"]) == FACT_SHAPE, name
        assert set(case["expected"]) == EXPECTED_SHAPE, name
        assert case["input"]["home_key"] == HK, name
        assert isinstance(case["input"]["snapshot_present"], bool), name
        assert isinstance(case["input"]["fetched_at_valid"], bool), name
        assert isinstance(case["expected"]["has_account_usage"], bool), name
        assert isinstance(case["expected"]["stale"], bool), name
        assert set(case["expected"]["remember"]) == {
            "early_return", "reason", "started", "targets", "accepted", "skipped",
            "started_after", "snapshots_after",
        }, name
        assert set(case["expected"]["claim"]) == {
            "claimed", "inflight_after", "last_try_after",
        }, name
        assert set(case["expected"]["refresh_providers"]) == {
            "deduped", "due", "threads", "inflight_after", "last_try_after",
        }, name
        assert set(case["expected"]["refresh_entries"]) == {
            "due", "threads", "inflight_after", "last_try_after",
        }, name


def test_real_helper_rules_are_pinned() -> None:
    """The Python constants and decision cores keep the behaviour the Rust port replays."""
    assert auc.REFRESH_AFTER_S == 120.0
    assert auc.SNAPSHOT_STALE_AFTER_S == 15 * 60.0

    # `_claim_refresh` / `_release_refresh` operate on injected state only.
    auc._inflight.clear()
    auc._last_try.clear()
    key = (HK, "openai", "", "")
    assert auc._claim_refresh(key, 1000.0) is True
    assert auc._claim_refresh(key, 1000.0) is False  # inflight
    auc._release_refresh(key)
    auc._last_try[key] = 1000.0 - 119.0
    assert auc._claim_refresh(key, 1000.0) is False  # tried too recently
    auc._last_try[key] = 1000.0 - 120.0
    assert auc._claim_refresh(key, 1000.0) is True  # boundary: exactly REFRESH_AFTER_S
    auc._inflight.clear()
    auc._last_try.clear()

    # `snapshot_is_stale` rejects a non-snapshot.
    assert auc.snapshot_is_stale(None) is True
