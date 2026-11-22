"""Fixture-freshness check for the F3 usage-gauge Rust parity replay.

The Rust integration test in rust/hermes_providers/tests/usage_gauges_parity.rs
replays migration/fixtures/usage_gauges.json byte-for-byte. This test keeps the
file honest against the pinned `agent/usage_gauges.py`, with the source's single
clock read patched to the recorded instant.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest import mock

from agent import usage_gauges as ug

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "usage_gauges.json"


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _obj(record: dict) -> ug.WindowGauge:
    return ug.WindowGauge(
        record["id"], record["scope"], record["label"],
        record["used_bp"], record.get("resets_at_ms"),
    )


def _dict(gauge: ug.WindowGauge) -> dict:
    return {
        "id": gauge.id,
        "scope": gauge.scope,
        "label": gauge.label,
        "used_bp": gauge.used_bp,
        "resets_at_ms": gauge.resets_at_ms,
    }


def test_paused_fixture_fresh() -> None:
    for case in _fixtures()["paused"]:
        assert ug.paused_for_payment(case["reason"]) == case["expected"], case["name"]


def test_gauge_fixture_fresh() -> None:
    for case in _fixtures()["gauge"]:
        gauge = _obj(case["gauge"])
        expected = case["expected"]
        assert gauge.full == expected["full"], case["name"]
        assert gauge.used_fraction == expected["used_fraction"], case["name"]
        assert ug.gauge_title(gauge) == expected["title"], case["name"]
        assert ug.gauge_limit_name(gauge) == expected["limit_name"], case["name"]
        assert ug.gauge_short(gauge) == expected["short"], case["name"]


def test_parse_fixture_fresh() -> None:
    for case in _fixtures()["parse"]:
        with mock.patch.object(ug.time, "time", return_value=case["now_ms"] / 1000.0):
            parsed = ug.parse_gauges(case["value"])
        actual = None if parsed is None else [_dict(g) for g in parsed]
        assert actual == case["expected"], case["name"]


def test_select_fixture_fresh() -> None:
    for case in _fixtures()["select"]:
        gauges = [_obj(record) for record in case["gauges"]]
        top = ug.top_tier_gauge(gauges)
        binding = ug.binding_gauge(gauges)
        assert {
            "all_scope": [g.id for g in ug.all_scope(gauges)],
            "top_tier": None if top is None else top.id,
            "binding": None if binding is None else binding.id,
        } == case["expected"], case["name"]


def test_fixture_shape_counts() -> None:
    data = _fixtures()
    assert len(data["paused"]) == 5
    assert len(data["gauge"]) == 6
    assert len(data["parse"]) == 8
    assert len(data["select"]) == 5
    assert sum(len(v) for v in data.values()) == 24
