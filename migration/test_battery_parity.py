"""Freshness guard for the F8 battery status-bar contract fixture.

Re-derives every case from the REAL helpers in ``agent.battery`` via
``gen_battery_fixtures`` (psutil, the monotonic clock, the cache slot and the
fresh reading are injected stand-ins) and compares with the committed fixture.
The Rust replay is ``rust/hermes_backend/tests/battery_parity.rs``. Freshness
only -- no crate build, no OS battery read, no real clock or environment.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import gen_battery_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "battery.json"

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"id", "facts", "expected"}
_FACT_KEYS = {"status", "raw", "cache"}
_STATUS_KEYS = {"available", "percent", "plugged"}
_RAW_KEYS = {"battery_present", "read_raises", "raw_percent", "raw_plugged"}
_CACHE_KEYS = {"use_cache", "now", "ttl", "cached", "fresh_status"}
_CACHE_ENTRY_KEYS = {"timestamp", "status"}
_EXPECTED_KEYS = {"charging", "category", "glyph", "format", "from_raw", "read", "clear"}
_READ_KEYS = {"cache_hit", "status"}

_CATEGORIES = {"good", "warn", "bad", "critical", "dim"}
_GLYPHS = {"⚡", "🔋"}
_CLEAR_VALUES = {"cleared"}


def _recorded() -> dict[str, Any]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _assert_status_shape(status: dict[str, Any], label: str) -> None:
    assert set(status) == _STATUS_KEYS, label
    assert isinstance(status["available"], bool), label
    assert status["percent"] is None or (
        isinstance(status["percent"], int) and not isinstance(status["percent"], bool)
    ), label
    assert status["plugged"] is None or isinstance(status["plugged"], bool), label


def test_fixture_matches_python_source_of_truth() -> None:
    gen._verify_python_contract()
    committed = _recorded()
    rebuilt = gen.build_fixture()
    assert committed == rebuilt

    # Independent recompute through the real helpers for every committed case.
    for case in committed["cases"]:
        assert case["expected"] == gen._expected(case["facts"]), case["id"]


def test_case_count_and_schema() -> None:
    data = _recorded()
    cases = data["cases"]
    assert 15 <= len(cases) <= 25
    assert len({case["id"] for case in cases}) == len(cases)
    assert data["schema"] == "hermes-battery-v1"
    assert "no OS battery API" in data["partial"]
    assert data["source"].startswith("agent.battery::")


def test_fact_shape_allowlist() -> None:
    """Every recorded fact/expectation dict matches the fixed shape exactly."""
    for case in _recorded()["cases"]:
        name = case["id"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name

        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        _assert_status_shape(facts["status"], f"{name}: status")

        raw = facts["raw"]
        assert set(raw) == _RAW_KEYS, name
        assert isinstance(raw["battery_present"], bool), name
        assert isinstance(raw["read_raises"], bool), name
        assert raw["raw_percent"] is None or isinstance(
            raw["raw_percent"], (int, float, str)
        ), name
        assert raw["raw_plugged"] is None or isinstance(raw["raw_plugged"], bool), name

        cache = facts["cache"]
        assert set(cache) == _CACHE_KEYS, name
        assert isinstance(cache["use_cache"], bool), name
        assert isinstance(cache["now"], (int, float)), name
        assert isinstance(cache["ttl"], (int, float)), name
        if cache["cached"] is not None:
            assert set(cache["cached"]) == _CACHE_ENTRY_KEYS, name
            assert isinstance(cache["cached"]["timestamp"], (int, float)), name
            _assert_status_shape(cache["cached"]["status"], f"{name}: cached.status")
        _assert_status_shape(cache["fresh_status"], f"{name}: fresh_status")


def test_expectation_vocabulary() -> None:
    for case in _recorded()["cases"]:
        name = case["id"]
        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert isinstance(expected["charging"], bool), name
        assert expected["category"] in _CATEGORIES, name
        assert expected["glyph"] in _GLYPHS, name
        assert isinstance(expected["format"], str), name
        _assert_status_shape(expected["from_raw"], f"{name}: from_raw")
        assert set(expected["read"]) == _READ_KEYS, name
        assert isinstance(expected["read"]["cache_hit"], bool), name
        _assert_status_shape(expected["read"]["status"], f"{name}: read.status")
        assert expected["clear"] in _CLEAR_VALUES, name


def test_branch_vocabulary_is_exercised() -> None:
    by_id = {case["id"]: case for case in _recorded()["cases"]}
    # Every category bucket, both glyphs, both cache outcomes and the raw
    # unavailable/clamp/round/invalid branches are all pinned by a case.
    assert {case["expected"]["category"] for case in by_id.values()} == _CATEGORIES
    assert {case["expected"]["glyph"] for case in by_id.values()} == _GLYPHS
    assert {case["expected"]["read"]["cache_hit"] for case in by_id.values()} == {True, False}
    assert by_id["raw_read_exception"]["expected"]["from_raw"] == {
        "available": False,
        "percent": None,
        "plugged": None,
    }
    assert by_id["raw_banker_825"]["expected"]["from_raw"]["percent"] == 82
    assert by_id["raw_banker_835"]["expected"]["from_raw"]["percent"] == 84
    assert by_id["raw_percent_invalid_string"]["expected"]["from_raw"]["percent"] is None
    assert by_id["raw_percent_over_100_string"]["expected"]["from_raw"]["percent"] == 100
    assert by_id["zero_percent_negative_clamp"]["expected"]["from_raw"]["percent"] == 0
    assert by_id["bad_boundary_20_stale_cache"]["expected"]["read"]["cache_hit"] is False
    assert by_id["warn_boundary_50_no_cache"]["expected"]["read"]["cache_hit"] is False
    assert by_id["charging_low_good"]["expected"]["read"]["cache_hit"] is True


def test_python_defaults_for_optional_facts() -> None:
    """Omitted optional fields resolve to BatteryStatus/Python defaults."""
    assert gen._status_from({"available": True}) == gen.battery.BatteryStatus(True, None, None)
    assert gen._status_from({"available": False, "percent": 42}) == gen.battery.BatteryStatus(
        False, 42, None
    )
    assert gen.battery._CACHE_TTL_SECONDS == 8.0  # type: ignore[attr-defined]


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in ("OPENAI_API_KEY", "api_key", "psutil.sensors_battery()", "os.environ"):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
