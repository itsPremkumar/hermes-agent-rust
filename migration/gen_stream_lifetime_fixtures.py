"""Record deterministic stream max-lifetime pure-decision fixtures (F3 stream lifetime).

Every case calls the REAL helpers in ``agent/stream_max_lifetime.py`` with the two
impure inputs injected, so the Rust port in ``rust/hermes_providers/src/stream_lifetime.rs``
can replay them byte-equal:

  * ``resolve_stream_max_lifetime(stale_timeout)`` reads ``agent.stream_max_lifetime``
    through ``hermes_cli.config.load_config_readonly``. A stub module in ``sys.modules``
    supplies the injected config value; no file/env/network is read.
  * ``StreamLifetime.exceeded(attempt)`` reads ``time.time()``. ``time.time`` is patched
    so ``started`` / ``now`` are injected; no real clock is read.

Pinned Python source / lines:
  * ``stream_max_lifetime.py:20-37`` — ``resolve_stream_max_lifetime`` (config value
    extraction, disabled/NaN guards, finite-stale-timeout floor).
  * ``stream_max_lifetime.py:52-73`` — ``StreamLifetime.__init__`` / ``.exceeded``
    (attempt change resets the timer; elapsed > cap returns elapsed and re-arms it).

Non-finite floats are encoded as string sentinels (``"inf"``/``"-inf"``/``"nan"``)
because JSON has no portable representation for them.
"""

from __future__ import annotations

import json
import math
import sys
import types
from pathlib import Path
from unittest.mock import patch

import agent.stream_max_lifetime as slm

OUT = Path(__file__).resolve().parent / "fixtures" / "stream_lifetime.json"


def _enc_float(value: float) -> float | str:
    """JSON-safe encoding of a float (inf/nan become string sentinels)."""
    if math.isinf(value):
        return "inf" if value > 0 else "-inf"
    if math.isnan(value):
        return "nan"
    return value


def _enc_config(value: object) -> dict:
    """Encode the injected config value with its Python type tag.

    The type tag is what drives ``isinstance(value, (int, float)) and not bool``
    in ``resolve_stream_max_lifetime`` (stream_max_lifetime.py:29).
    """
    if isinstance(value, bool):
        return {"kind": "bool", "value": value}
    if isinstance(value, int):
        return {"kind": "int", "value": value}
    if isinstance(value, float):
        return {"kind": "float", "value": _enc_float(value)}
    if isinstance(value, str):
        return {"kind": "str"}
    return {"kind": "null"}


def resolve_ref(config_value: object, stale_timeout: float | None) -> float:
    """Call the real ``resolve_stream_max_lifetime`` with an injected config value.

    A stub ``hermes_cli.config`` module keeps the function's local import
    (stream_max_lifetime.py:25) from touching the real config loader.
    """
    cfg = {"agent": {"stream_max_lifetime": config_value}}
    stub = types.ModuleType("hermes_cli.config")
    stub.load_config_readonly = lambda: cfg
    saved_parent = sys.modules.get("hermes_cli")
    if saved_parent is None:
        parent = types.ModuleType("hermes_cli")
        parent.__path__ = []
        sys.modules["hermes_cli"] = parent
    saved_cfg = sys.modules.get("hermes_cli.config")
    sys.modules["hermes_cli.config"] = stub
    try:
        return slm.resolve_stream_max_lifetime(stale_timeout)
    finally:
        if saved_cfg is None:
            sys.modules.pop("hermes_cli.config", None)
        else:
            sys.modules["hermes_cli.config"] = saved_cfg
        if saved_parent is None:
            sys.modules.pop("hermes_cli", None)


def exceeded_ref(
    cap: float,
    prev_attempt: int | None,
    started: float,
    attempt: int | None,
    now: float,
) -> dict:
    """Call the real ``StreamLifetime.exceeded`` with an injected clock, then
    record its return value and the post-call state (the method mutates both).
    """
    with patch.object(slm.time, "time", lambda: now):
        lifetime = slm.StreamLifetime(cap)
        lifetime.attempt = prev_attempt
        lifetime.started = started
        elapsed = lifetime.exceeded(attempt)
        after_attempt, after_started = lifetime.attempt, lifetime.started

    # Derive the branch the real method took, straight from the pinned conditions.
    if not cap:  # stream_max_lifetime.py:63
        verdict = "disabled"
    elif attempt != prev_attempt:  # :66
        verdict = "new_attempt"
    elif now - started <= cap:  # :70
        verdict = "within_cap"
    else:  # :71-73
        verdict = "exceeded"
    if (elapsed is not None) != (verdict == "exceeded"):
        raise AssertionError(f"verdict/return mismatch: {verdict} / {elapsed}")

    return {
        "expected_elapsed": None if elapsed is None else _enc_float(elapsed),
        "expected_verdict": verdict,
        "expected_attempt": after_attempt,
        "expected_started": _enc_float(after_started),
    }


def main() -> None:
    fixture: dict = {}

    # resolve_stream_max_lifetime (14): config extraction + cap/floor guards.
    resolve_cases = [
        ("configured_int_floored_by_stale", 60, 180.0),
        ("configured_int_ignores_infinite_stale", 60, float("inf")),
        ("configured_int_no_stale", 60, None),
        ("configured_int_larger_than_stale", 60, 30.0),
        ("configured_float", 45.5, None),
        ("bool_is_not_numeric", True, 180.0),
        ("string_is_not_numeric", "60", 180.0),
        ("null_is_not_numeric", None, 180.0),
        ("zero_is_off", 0, 180.0),
        ("negative_is_off", -5, 180.0),
        ("infinite_config_is_off", float("inf"), 60.0),
        ("nan_config_is_off", float("nan"), 60.0),
        ("nan_stale_is_ignored", 60, float("nan")),
        ("negative_infinite_stale_is_ignored", 60, float("-inf")),
    ]
    fixture["resolve_stream_max_lifetime"] = [
        {
            "name": name,
            "configured": _enc_config(config_value),
            "stale_timeout": None if stale is None else _enc_float(stale),
            "expected": _enc_float(resolve_ref(config_value, stale)),
        }
        for name, config_value, stale in resolve_cases
    ]

    # exceeded (10): cap-off / attempt reset / within-cap / cap kill + re-arm.
    exceed_cases = [
        ("cap_off", 0.0, None, 100.0, 1, 500.0),
        ("new_attempt_from_none", 60.0, None, 100.0, 1, 110.0),
        ("attempt_changed", 60.0, 1, 100.0, 2, 130.0),
        ("within_cap", 60.0, 1, 100.0, 1, 150.0),
        ("exactly_at_cap", 60.0, 1, 100.0, 1, 160.0),
        ("cap_kill_rearms", 60.0, 1, 100.0, 1, 200.0),
        ("after_kill_within_cap", 60.0, 1, 200.0, 1, 210.0),
        ("negative_cap_is_active", -5.0, 1, 100.0, 1, 101.0),
        ("fractional_within_cap", 1.5, 1, 0.5, 1, 2.0),
        ("fractional_cap_kill", 1.25, 1, 0.5, 1, 2.0),
    ]
    fixture["exceeded"] = [
        {
            "name": name,
            "cap": _enc_float(cap),
            "prev_attempt": prev_attempt,
            "started": _enc_float(started),
            "attempt": attempt,
            "now": _enc_float(now),
            **exceeded_ref(cap, prev_attempt, started, attempt, now),
        }
        for name, cap, prev_attempt, started, attempt, now in exceed_cases
    ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixture, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in fixture.values())} cases)")


if __name__ == "__main__":
    main()
