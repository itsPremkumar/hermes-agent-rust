"""Record the F8 battery status-bar contract from the real Python helpers.

This is a **read-only** generator: it imports the real helpers from
``agent.battery`` and drives them with injected facts only. Every side effect is
replaced with an injected stand-in via ``unittest.mock.patch``:

* ``psutil`` (imported inside ``_read_battery_uncached``) -> a fake module whose
  ``sensors_battery`` returns an injected value object / raises, so the real
  percent-clamp/round and plugged-normalisation body is exercised without any
  real OS battery API;
* ``battery.time.monotonic`` -> an injected clock value (no real clock);
* ``battery._cache`` -> an injected ``(timestamp, status)`` tuple or ``None``
  (no cross-case global state);
* ``battery._read_battery_uncached`` inside ``read_battery`` -> an injected
  "fresh status" (no psutil read during the cache decision).

The expected values are category/glyph/format strings, status value objects and
booleans — never a real user path, secret, clock reading or network state. The
Rust port is ``rust/hermes_backend/src/battery.rs``; its replay is
``rust/hermes_backend/tests/battery_parity.rs``; the freshness guard is
``migration/test_battery_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_battery_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.battery as battery  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "battery.json"

Cases = list[dict[str, Any]]

_STATUS_KEYS = ("available", "percent", "plugged")
_RAW_KEYS = ("battery_present", "read_raises", "raw_percent", "raw_plugged")
_CACHE_KEYS = ("use_cache", "now", "ttl", "cached", "fresh_status")


# --- injected value objects -------------------------------------------------

def _status_spec(
    available: bool,
    percent: int | None = None,
    plugged: bool | None = None,
) -> dict[str, Any]:
    """A status spec mirroring BatteryStatus's declared defaults."""
    return {"available": available, "percent": percent, "plugged": plugged}


def _raw_spec(
    battery_present: bool,
    raw_percent: Any = None,
    raw_plugged: bool | None = None,
    *,
    read_raises: bool = False,
) -> dict[str, Any]:
    return {
        "battery_present": battery_present,
        "read_raises": read_raises,
        "raw_percent": raw_percent,
        "raw_plugged": raw_plugged,
    }


def _cache_spec(
    *,
    use_cache: bool = True,
    now: float = 10.0,
    ttl: float = battery._CACHE_TTL_SECONDS,
    cached: tuple[float, dict[str, Any]] | None = None,
    fresh_status: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "use_cache": use_cache,
        "now": now,
        "ttl": ttl,
        "cached": None
        if cached is None
        else {"timestamp": cached[0], "status": cached[1]},
        "fresh_status": fresh_status or _status_spec(False),
    }


def _status_from(spec: dict[str, Any]) -> Any:
    """Build a real BatteryStatus from a spec, honouring Python's defaults."""
    return battery.BatteryStatus(
        available=spec["available"],
        percent=spec.get("percent"),
        plugged=spec.get("plugged"),
    )


def _status_view(status: Any) -> dict[str, Any]:
    return {
        "available": status.available,
        "percent": status.percent,
        "plugged": status.plugged,
    }


class _FakeBattery:
    """An injected stand-in for ``psutil.sensors_battery()``'s result."""

    def __init__(self, percent: Any, plugged: bool | None) -> None:
        self.percent = percent
        self.power_plugged = plugged


def _fake_psutil_module(spec: dict[str, Any]) -> types.ModuleType:
    module = types.ModuleType("psutil")

    def sensors_battery() -> Any:
        if spec["read_raises"]:
            raise RuntimeError("injected psutil read failure")
        if not spec["battery_present"]:
            return None
        return _FakeBattery(spec["raw_percent"], spec["raw_plugged"])

    module.sensors_battery = sensors_battery  # type: ignore[attr-defined]
    return module


# --- the injected evaluation ------------------------------------------------

def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every expected output through the REAL agent.battery helpers."""
    status = _status_from(facts["status"])

    # The real `_read_battery_uncached` body, with psutil injected via sys.modules.
    fake = _fake_psutil_module(facts["raw"])
    with patch.dict(sys.modules, {"psutil": fake}):
        from_raw = battery._read_battery_uncached()

    # The real `read_battery` cache decision, with clock/cache/read injected.
    cache = facts["cache"]
    cached_spec = cache["cached"]
    cached = None
    if cached_spec is not None:
        cached = (cached_spec["timestamp"], _status_from(cached_spec["status"]))
    fresh = _status_from(cache["fresh_status"])
    with (
        patch.object(battery.time, "monotonic", lambda: cache["now"]),
        patch.object(battery, "_cache", cached),
        patch.object(battery, "_read_battery_uncached", lambda: fresh),
    ):
        result = battery.read_battery(use_cache=cache["use_cache"])
        cache_hit = cached is not None and result is cached[1]

    # The real `clear_cache` body over an injected cache slot.
    with patch.object(battery, "_cache", ("injected", status)):
        battery.clear_cache()
        cleared = "cleared" if battery._cache is None else "not_cleared"

    return {
        "charging": status.charging,
        "category": battery.battery_category(status),
        "glyph": battery.battery_glyph(status),
        "format": battery.format_battery(status),
        "from_raw": _status_view(from_raw),
        "read": {"cache_hit": cache_hit, "status": _status_view(result)},
        "clear": cleared,
    }


def _case(case_id: str, facts: dict[str, Any]) -> dict[str, Any]:
    return {"id": case_id, "facts": facts, "expected": _expected(facts)}


def build_cases() -> Cases:
    """24 deterministic cases spanning every category, glyph, raw and cache branch."""
    d = _status_spec  # shorthand for injected status specs
    return [
        _case(
            "unavailable_dim",
            {
                "status": d(False, 50, True),
                "raw": _raw_spec(False),
                "cache": _cache_spec(fresh_status=d(False)),
            },
        ),
        _case(
            "critical_low_discharging",
            {
                "status": d(True, 7, False),
                "raw": _raw_spec(True, 7.4, False),
                "cache": _cache_spec(now=5.0, cached=(4.0, d(True, 7, False))),
            },
        ),
        _case(
            "critical_boundary_10",
            {
                "status": d(True, 10, False),
                "raw": _raw_spec(True, 10.0, False),
                "cache": _cache_spec(now=9.0, cached=(5.0, d(True, 10, False))),
            },
        ),
        _case(
            "bad_11",
            {
                "status": d(True, 11, False),
                "raw": _raw_spec(True, 11.0, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "bad_boundary_20_stale_cache",
            {
                "status": d(True, 20, False),
                "raw": _raw_spec(True, 20.0, False),
                # now - timestamp == ttl -> NOT fresh (strict `<`).
                "cache": _cache_spec(now=8.0, ttl=8.0, cached=(0.0, d(True, 20, False))),
            },
        ),
        _case(
            "warn_21_stale_cache",
            {
                "status": d(True, 21, False),
                "raw": _raw_spec(True, 21.0, False),
                "cache": _cache_spec(now=20.0, cached=(5.0, d(True, 21, False))),
            },
        ),
        _case(
            "warn_boundary_50_no_cache",
            {
                "status": d(True, 50, False),
                "raw": _raw_spec(True, 50.0, False),
                "cache": _cache_spec(use_cache=False, cached=(9.9, d(True, 50, False))),
            },
        ),
        _case(
            "good_51",
            {
                "status": d(True, 51, False),
                "raw": _raw_spec(True, 51.0, False),
                "cache": _cache_spec(fresh_status=d(True, 51, False)),
            },
        ),
        _case(
            "good_full_100",
            {
                "status": d(True, 100, False),
                "raw": _raw_spec(True, 100.0, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "zero_percent_negative_clamp",
            {
                "status": d(True, 0, False),
                "raw": _raw_spec(True, -5.2, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "charging_low_good",
            {
                "status": d(True, 5, True),
                "raw": _raw_spec(True, 5.0, True),
                "cache": _cache_spec(now=7.99, cached=(0.0, d(True, 5, True))),
            },
        ),
        _case(
            "charging_full_over_clamp",
            {
                "status": d(True, 100, True),
                "raw": _raw_spec(True, 105.7, True),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "dim_none_percent_charging",
            {
                "status": d(True, None, True),
                "raw": _raw_spec(True, None, True),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "dim_unavailable_plugged_glyph",
            {
                "status": d(False, None, True),
                "raw": _raw_spec(False, None, True),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_banker_825",
            {
                "status": d(True, 82, False),
                "raw": _raw_spec(True, 82.5, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_banker_835",
            {
                "status": d(True, 84, False),
                "raw": _raw_spec(True, 83.5, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_banker_95",
            {
                "status": d(True, 10, False),
                "raw": _raw_spec(True, 9.5, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_banker_105",
            {
                "status": d(True, 10, False),
                "raw": _raw_spec(True, 10.5, False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_percent_numeric_string",
            {
                "status": d(True, 82, False),
                "raw": _raw_spec(True, "82", False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_percent_invalid_string",
            {
                "status": d(True, None, False),
                "raw": _raw_spec(True, "abc", False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_percent_over_100_string",
            {
                "status": d(True, 100, False),
                "raw": _raw_spec(True, "105.7", False),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_read_exception",
            {
                "status": d(False),
                "raw": _raw_spec(True, 42.0, False, read_raises=True),
                "cache": _cache_spec(),
            },
        ),
        _case(
            "raw_plugged_false_explicit",
            {
                "status": d(True, 50, False),
                "raw": _raw_spec(True, 50.0, False),
                "cache": _cache_spec(fresh_status=d(True, 50, False)),
            },
        ),
        _case(
            "raw_plugged_true_explicit",
            {
                "status": d(True, 50, True),
                "raw": _raw_spec(True, 50.0, True),
                "cache": _cache_spec(),
            },
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper surface the Rust port relies on (drift fails generation)."""
    for name in (
        "_read_battery_uncached",
        "read_battery",
        "clear_cache",
        "battery_category",
        "battery_glyph",
        "format_battery",
    ):
        assert callable(getattr(battery, name)), f"missing real helper: {name}"
    assert isinstance(getattr(battery.BatteryStatus, "charging"), property)
    assert battery._CACHE_TTL_SECONDS == 8.0  # type: ignore[attr-defined]
    assert (
        battery.CATEGORY_GOOD,
        battery.CATEGORY_WARN,
        battery.CATEGORY_BAD,
        battery.CATEGORY_CRITICAL,
        battery.CATEGORY_DIM,
    ) == ("good", "warn", "bad", "critical", "dim")
    assert list(dict(battery._LEVEL_CATEGORIES)) == [10, 20, 50]  # type: ignore[attr-defined]


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    return {
        "schema": "hermes-battery-v1",
        "partial": (
            "pure decisions only: psutil reading, monotonic clock, cache slot "
            "and whole status objects are injected facts; no OS battery API, "
            "env, clock, fs, network or secret values"
        ),
        "source": (
            "agent.battery::BatteryStatus.charging + _read_battery_uncached + "
            "read_battery + clear_cache + battery_category + battery_glyph + "
            "format_battery"
        ),
        "cases": build_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
