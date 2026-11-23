"""Record deterministic F3 Nous rate-guard PURE decisions from pinned Python.

Every case drives a REAL helper (verified by grep in `agent/nous_rate_guard.py`,
`agent/rate_limit_tracker.py` and `agent/retry_utils.py`):

* ``_parse_reset_seconds`` — header reset estimate.
* ``_parse_buckets_from_headers`` / ``_has_exhausted_bucket`` — header bucket
  classification via ``_is_exhausted``.
* ``_has_exhausted_bucket_in_object`` — last-known-state bucket classification.
* ``is_genuine_nous_rate_limit`` — the composed account-vs-upstream 429 decision.
* ``is_long_welcome_rate_limit`` — the welcome-tier long-wait decision.
* ``welcome_refusal_from_headers`` — header-derived welcome refusal.
* ``format_remaining`` — alias of ``rate_limit_tracker._fmt_seconds``.

The impure seams are injected from the fixture, never executed: the rate-limit
state file / ``time.time()`` (no ``record_nous_rate_limit`` /
``nous_rate_limit_remaining`` / ``_state_path`` calls), the clock-backed
``RateLimitBucket.remaining_seconds_now`` property (a plain injected float on a
duck-typed ``SimpleNamespace`` bucket), and the HTTP-date arm of
``parse_retry_after_seconds`` (numeric waits only). ``retry_after`` in welcome
refusal facts is pre-normalised with the real ``_safe_float(value, 0.0)``, which
is the caller-side parsing step.

Run with the pinned test python:
    <test python> migration/gen_nous_rate_guard_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

patch = mock.patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.nous_rate_guard as nrg
from agent.rate_limit_tracker import _safe_float

OUT = _REPO / "migration" / "fixtures" / "nous_rate_guard.json"

_BUCKET_ATTRS = ("requests_min", "requests_hour", "tokens_min", "tokens_hour")


def _headers(pairs: list[list[str]] | None) -> dict[str, str] | None:
    return dict(pairs) if pairs else None


def _state(facts: dict | None) -> SimpleNamespace | None:
    """Duck-typed RateLimitState with injected, clock-free bucket values."""
    if facts is None:
        return None
    state = SimpleNamespace()
    for attr in _BUCKET_ATTRS:
        bucket = facts.get(attr)
        if bucket is None:
            setattr(state, attr, None)
        else:
            setattr(
                state,
                attr,
                SimpleNamespace(
                    limit=bucket["limit"],
                    remaining=bucket["remaining"],
                    reset_seconds=bucket["reset_seconds"],
                    remaining_seconds_now=bucket["remaining_seconds_now"],
                ),
            )
    return state


def _welcome_ctx(refusal: dict | None) -> dict:
    if refusal is None:
        return {}
    return {
        "welcome_refusal": {
            "reason": refusal["reason"],
            "retry_after": refusal["raw_retry_after"],
        }
    }


def _normalized_retry_after(refusal: dict | None) -> float:
    if refusal is None:
        return 0.0
    return float(_safe_float(refusal["raw_retry_after"], 0.0))


def _welcome_facts(refusal: dict | None) -> dict | None:
    if refusal is None:
        return None
    return {
        "reason": refusal["reason"],
        "retry_after": _normalized_retry_after(refusal),
    }


def _bucket(limit: int, remaining: int, reset: float, now: float | None) -> dict:
    return {
        "limit": limit,
        "remaining": remaining,
        "reset_seconds": reset,
        "remaining_seconds_now": now,
    }


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── reset estimate from headers (5) ───────────────────────────────────────
    reset_cases = [
        ("hourly_header_wins", [["X-Ratelimit-Reset-Requests-1h", "1200"]], 1200.0),
        ("per_minute_fallback", [["x-ratelimit-reset-requests", "45"]], 45.0),
        ("retry_after_fallback", [["Retry-After", "600"]], 600.0),
        ("empty_headers", [], None),
        (
            "zero_and_invalid_are_ignored",
            [
                ["x-ratelimit-reset-requests-1h", "0"],
                ["x-ratelimit-reset-requests", "abc"],
                ["retry-after", "0"],
            ],
            None,
        ),
    ]
    f["parse_reset_seconds"] = [
        {
            "name": name,
            "facts": {"headers": pairs},
            "expected": {"reset_seconds": nrg._parse_reset_seconds(_headers(pairs))},
        }
        for name, pairs, _expected in reset_cases
    ]

    # ── bucket parsing (3) ────────────────────────────────────────────────────
    all_buckets = [
        ["X-Ratelimit-Limit-Requests", "200"],
        ["x-ratelimit-remaining-requests", "198"],
        ["x-ratelimit-reset-requests", "40"],
        ["x-ratelimit-limit-requests-1h", "800"],
        ["x-ratelimit-remaining-requests-1h", "0"],
        ["x-ratelimit-reset-requests-1h", "3100"],
        ["x-ratelimit-limit-tokens", "800000"],
        ["x-ratelimit-remaining-tokens", "790000"],
        ["x-ratelimit-reset-tokens", "30"],
        ["x-ratelimit-limit-tokens-1h", "8000000"],
        ["x-ratelimit-remaining-tokens-1h", "0"],
        ["x-ratelimit-reset-tokens-1h", "2000"],
    ]
    bucket_pairs = [
        ("four_buckets_mixed_case", all_buckets),
        ("no_rate_limit_headers", [["content-type", "application/json"]]),
        (
            "malformed_values_skipped",
            [
                ["x-ratelimit-remaining-requests", "abc"],
                ["x-ratelimit-reset-requests", "12"],
                ["x-ratelimit-remaining-tokens", "3.9"],
            ],
        ),
    ]
    f["bucket_parsing"] = []
    for name, pairs in bucket_pairs:
        parsed = nrg._parse_buckets_from_headers(_headers(pairs))
        f["bucket_parsing"].append(
            {
                "name": name,
                "facts": {"headers": pairs},
                "expected": {
                    "buckets": [
                        {"tag": tag, "remaining": remaining, "reset": reset}
                        for tag, (remaining, reset) in parsed.items()
                    ]
                },
            }
        )

    # ── genuine account-vs-upstream classification (4) ───────────────────────
    exhausted_headers = [
        ["x-ratelimit-limit-requests-1h", "800"],
        ["x-ratelimit-remaining-requests-1h", "0"],
        ["x-ratelimit-reset-requests-1h", "3100"],
        ["x-ratelimit-remaining-requests", "198"],
        ["x-ratelimit-reset-requests", "40"],
    ]
    genuine_cases = [
        (
            "exhausted_hourly_in_headers",
            exhausted_headers,
            None,
            True,
        ),
        (
            "short_reset_in_headers_is_upstream",
            [
                ["x-ratelimit-remaining-requests", "0"],
                ["x-ratelimit-reset-requests", "40"],
            ],
            None,
            False,
        ),
        ("bare_429_no_headers", [["content-type", "application/json"]], None, False),
        (
            "last_known_state_exhausted",
            [["content-type", "application/json"]],
            {"requests_hour": _bucket(800, 0, 900.0, 600.0)},
            True,
        ),
    ]
    f["genuine_verdict"] = []
    for name, pairs, state, _expected in genuine_cases:
        state_obj = _state(state)
        f["genuine_verdict"].append(
            {
                "name": name,
                "facts": {"headers": pairs, "state": state},
                "expected": {
                    "genuine": nrg.is_genuine_nous_rate_limit(
                        headers=_headers(pairs), last_known_state=state_obj
                    ),
                    "exhausted_from_headers": nrg._has_exhausted_bucket(
                        nrg._parse_buckets_from_headers(_headers(pairs))
                    ),
                    "exhausted_from_state": (
                        nrg._has_exhausted_bucket_in_object(state_obj)
                        if state_obj
                        else False
                    ),
                },
            }
        )

    # ── welcome-tier long-wait decision (4) ──────────────────────────────────
    welcome_cases = [
        (
            "rate_limited_long_wait",
            {"reason": "rate_limited", "raw_retry_after": 410},
            True,
        ),
        (
            "rate_limited_short_wait",
            {"reason": "rate_limited", "raw_retry_after": 5},
            False,
        ),
        (
            "at_capacity_long_wait",
            {"reason": "at_capacity", "raw_retry_after": 600},
            False,
        ),
        ("missing_refusal", None, False),
    ]
    f["welcome_long_wait"] = [
        {
            "name": name,
            "facts": {"welcome_refusal": _welcome_facts(refusal)},
            "expected": {
                "long_wait": nrg.is_long_welcome_rate_limit(_welcome_ctx(refusal))
            },
        }
        for name, refusal, _expected in welcome_cases
    ]

    # ── welcome refusal derived from headers (4) ─────────────────────────────
    welcome_header_cases = [
        (
            "exhausted_hourly_beats_header_wait",
            [
                ["x-ratelimit-remaining-requests-1h", "0"],
                ["x-ratelimit-reset-requests-1h", "600"],
                ["retry-after", "5"],
            ],
            None,
        ),
        (
            "healthy_bucket_uses_retry_after",
            [
                ["x-ratelimit-remaining-requests", "50"],
                ["x-ratelimit-reset-requests", "30"],
                ["retry-after", "5"],
            ],
            None,
        ),
        (
            "empty_bucket_short_reset",
            [
                ["x-ratelimit-remaining-requests", "0"],
                ["x-ratelimit-reset-requests", "10"],
            ],
            None,
        ),
        (
            "body_wait_used_without_headers",
            [["content-type", "application/json"]],
            410.0,
        ),
    ]
    f["welcome_from_headers"] = []
    for name, pairs, body_wait in welcome_header_cases:
        verdict = nrg.welcome_refusal_from_headers(_headers(pairs), body_wait=body_wait)
        f["welcome_from_headers"].append(
            {
                "name": name,
                "facts": {"headers": pairs, "body_wait": body_wait},
                "expected": {
                    "reason": verdict["reason"],
                    "retry_after": verdict["retry_after"],
                },
            }
        )

    # ── duration formatting (3) ───────────────────────────────────────────────
    f["format_remaining"] = [
        {
            "name": name,
            "facts": {"seconds": seconds},
            "expected": {"text": nrg.format_remaining(seconds)},
        }
        for name, seconds in [
            ("sub_minute", 58.0),
            ("minutes_and_seconds", 134.0),
            ("hours_and_minutes", 3720.0),
        ]
    ]

    # ── composed verdict (2) ──────────────────────────────────────────────────
    combined_cases = [
        (
            "all_signals",
            exhausted_headers,
            None,
            {"requests_hour": _bucket(800, 0, 900.0, 300.0)},
            {"reason": "rate_limited", "raw_retry_after": 410},
            None,
        ),
        (
            "upstream_only",
            [
                ["x-ratelimit-remaining-requests", "50"],
                ["x-ratelimit-reset-requests", "30"],
            ],
            None,
            {"requests_hour": _bucket(800, 10, 900.0, 30.0)},
            {"reason": "at_capacity", "raw_retry_after": 5},
            None,
        ),
    ]
    f["combined_verdict"] = []
    for name, pairs, body_wait, state, refusal, _unused in combined_cases:
        state_obj = _state(state)
        verdict = nrg.welcome_refusal_from_headers(_headers(pairs), body_wait=body_wait)
        f["combined_verdict"].append(
            {
                "name": name,
                "facts": {
                    "headers": pairs,
                    "body_wait": body_wait,
                    "state": state,
                    "welcome_refusal": _welcome_facts(refusal),
                },
                "expected": {
                    "genuine_rate_limit": nrg.is_genuine_nous_rate_limit(
                        headers=_headers(pairs), last_known_state=state_obj
                    ),
                    "exhausted_from_headers": nrg._has_exhausted_bucket(
                        nrg._parse_buckets_from_headers(_headers(pairs))
                    ),
                    "exhausted_from_state": (
                        nrg._has_exhausted_bucket_in_object(state_obj)
                        if state_obj
                        else False
                    ),
                    "welcome_long_wait": nrg.is_long_welcome_rate_limit(
                        _welcome_ctx(refusal)
                    ),
                    "welcome_reason": verdict["reason"],
                    "welcome_retry_after": verdict["retry_after"],
                },
            }
        )

    total = sum(len(cases) for cases in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(f, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
