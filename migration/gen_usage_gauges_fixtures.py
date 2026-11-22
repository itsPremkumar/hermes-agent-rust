"""Record F3 usage-gauge pure-helper fixtures from the pinned Python.

Source of truth (imported, never re-implemented here):
  * agent/usage_gauges.py -- paused_for_payment, WindowGauge.full,
    WindowGauge.used_fraction, parse_gauges, _plausible_reset_ms,
    all_scope, top_tier_gauge, binding_gauge and the word helpers.

The one clock read in the Python source (`time.time()` inside
`_plausible_reset_ms`) is patched to a fixed instant, which the Rust side
receives as `GaugeFacts.now_ms`. No network, no env, no live account lookups.

Regenerate with:
  <__HERMES_TEST_PYTHON> migration/gen_usage_gauges_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest import mock

from agent import usage_gauges as ug

OUT = Path(__file__).resolve().parent / "fixtures" / "usage_gauges.json"

# 2023-11-14T22:13:20Z, exactly representable as a float after /1000.
NOW_MS = 1_700_000_000_000


def _g(gid: str, scope: str, label: str, used_bp: int,
       resets_at_ms: int | None = None) -> dict:
    return {
        "id": gid,
        "scope": scope,
        "label": label,
        "used_bp": used_bp,
        "resets_at_ms": resets_at_ms,
    }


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


def _paused_cases() -> list[dict]:
    cases: list[dict] = []
    for name, reason in (
        ("payment_past_due", "payment_past_due"),
        ("near_miss_reason", "payment_past due"),
        ("unknown_reason", "unknown"),
        ("no_reason", None),
        ("bool_reason", True),
    ):
        cases.append({
            "name": name,
            "reason": reason,
            "expected": ug.paused_for_payment(reason),
        })
    return cases


def _gauge_cases() -> list[dict]:
    records = [
        ("day_half", _g("day", ug.SCOPE_ALL, "Daily", 5_000)),
        ("day_full", _g("day", ug.SCOPE_ALL, "Daily", ug.BP_FULL, 1_000)),
        ("week_over_full", _g("week", ug.SCOPE_ALL, "Weekly", ug.BP_FULL + 2, 2_000)),
        ("unknown_id_falls_back_to_label", _g("promo", ug.SCOPE_ALL, "Promo allowance", 2_500)),
        ("top_tier_known_words", _g("top_tier", ug.SCOPE_TOP_TIER, "Server label", 9_999)),
        ("negative_clamps_low", _g("month", ug.SCOPE_ALL, "Monthly", -100)),
    ]
    cases: list[dict] = []
    for name, record in records:
        gauge = _obj(record)
        cases.append({
            "name": name,
            "gauge": record,
            "expected": {
                "full": gauge.full,
                "used_fraction": gauge.used_fraction,
                "title": ug.gauge_title(gauge),
                "limit_name": ug.gauge_limit_name(gauge),
                "short": ug.gauge_short(gauge),
            },
        })
    return cases


def _parse_cases() -> list[dict]:
    cap = ug._RESET_MAX_AHEAD_MS
    cases: list[dict] = []

    def add(name: str, value: object) -> None:
        with mock.patch.object(ug.time, "time", return_value=NOW_MS / 1000.0):
            parsed = ug.parse_gauges(value)
        cases.append({
            "name": name,
            "value": value,
            "now_ms": NOW_MS,
            "expected": None if parsed is None else [_dict(g) for g in parsed],
        })

    add("array_valid", [
        _g("day", ug.SCOPE_ALL, "Daily", 5_000, NOW_MS + 100),
        _g("top_tier", ug.SCOPE_TOP_TIER, "  Big models  ", 9_000),
    ])
    add("header_string", json.dumps([
        _g("day", ug.SCOPE_ALL, "Daily", 1_234),
    ]))
    add("empty_list", [])
    add("bad_json_string", "not json")
    add("not_a_list", {"id": "day", "scope": "all", "used_bp": 5_000})
    add("drop_invalid_entries", [
        42,
        {"scope": "all", "used_bp": 1},
        {"id": "", "scope": "all", "used_bp": 1},
        {"id": "bad_scope", "scope": "regional", "used_bp": 1},
        {"id": "bool_bp", "scope": "all", "used_bp": True},
        {"id": "float_bp", "scope": "all", "used_bp": 1.0},
        {"id": "negative_bp", "scope": "all", "used_bp": -1},
        {"id": "over_bp", "scope": "all", "used_bp": ug.BP_FULL + 1},
        _g("good", ug.SCOPE_ALL, "Good", 1),
        _g("good", ug.SCOPE_TOP_TIER, "Duplicate", 5_000),
    ])
    add("label_fallback", [
        {"id": "day", "scope": "all", "used_bp": 10},
        {"id": "week", "scope": "all", "used_bp": 20, "label": "   "},
        {"id": "month", "scope": "all", "used_bp": 30, "label": "  Monthly plan  "},
    ])
    add("reset_boundaries", [
        _g("at_cap", ug.SCOPE_ALL, "At cap", 1, NOW_MS + cap),
        _g("in_the_past", ug.SCOPE_ALL, "Past", 1, 1_000),
        _g("zero", ug.SCOPE_ALL, "Zero", 1, 0),
        _g("too_far_ahead", ug.SCOPE_ALL, "Ahead", 1, NOW_MS + cap + 1),
        {"id": "bool_reset", "scope": "all", "used_bp": 1, "resets_at_ms": True},
    ])
    return cases


def _select_cases() -> list[dict]:
    full_day = _g("day", ug.SCOPE_ALL, "Day", ug.BP_FULL, 1_000)
    full_week = _g("week", ug.SCOPE_ALL, "Week", ug.BP_FULL, 5_000)
    top_tier = _g("top_tier", ug.SCOPE_TOP_TIER, "Top tier", ug.BP_FULL)
    specs = [
        ("full_day_and_week", [full_day, full_week]),
        ("none_full", [
            _g("day", ug.SCOPE_ALL, "Day", 3_000),
            _g("week", ug.SCOPE_ALL, "Week", 8_000),
        ]),
        ("tie_on_fullest", [
            _g("day", ug.SCOPE_ALL, "Day", 5_000),
            _g("week", ug.SCOPE_ALL, "Week", 5_000),
        ]),
        ("with_top_tier", [
            _g("day", ug.SCOPE_ALL, "Day", 2_000),
            top_tier,
        ]),
        ("no_all_scope", [top_tier]),
    ]
    cases: list[dict] = []
    for name, records in specs:
        gauges = [_obj(record) for record in records]
        top = ug.top_tier_gauge(gauges)
        binding = ug.binding_gauge(gauges)
        cases.append({
            "name": name,
            "gauges": records,
            "expected": {
                "all_scope": [g.id for g in ug.all_scope(gauges)],
                "top_tier": None if top is None else top.id,
                "binding": None if binding is None else binding.id,
            },
        })
    return cases


def main() -> None:
    fixtures = {
        "paused": _paused_cases(),
        "gauge": _gauge_cases(),
        "parse": _parse_cases(),
        "select": _select_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in fixtures.values())} cases)")


if __name__ == "__main__":
    main()
