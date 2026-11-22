"""Record deterministic prompt-cache clock / TTL pure-helper results from the pinned Python.

F3 port of the CPU-bound, injected-fact subset of ``agent/prompt_cache_clock.py``
(the real module is imported below, not re-implemented):

* TTL tier lookup ``TTL_SECONDS`` and ``_is_gpt_56_plus`` (178-180).
* ``classify_route`` (183-197) — the route-class decision. Its only impure
  dependency, ``route_ttl_ceiling`` (a config/profile read in the real module),
  is replaced with an injected per-case fact; ``base_url_host_matches`` /
  ``base_url_hostname`` are already pure and run unmodified.
* ``_written_tiers`` (200-201) and every ``_rule_*`` verdict builder (204-246)
  plus the ``_RULES`` dispatch (249-257).
* The refresh rules ``_refresh_restart`` / ``_refresh_openai`` (260-271).
* ``_fold_coverage`` (275-292), ``_ends`` (295-300), ``_confidence`` (303-310).
* The identity/expiry checks ``_invalid_reason`` (378-389) and
  ``_saved_route_changed`` (585-593).
* The clock-window decisions ``cache_certainly_warm`` (619-622) and
  ``cache_certainly_cold`` (625-631), always with an injected ``now`` (never a
  real clock read), and ``_duration`` (641-649).

Every case is a closed set of literal facts (times, tiers, generations, routes,
windows). No real clock, env, user home, config, network, filesystem, lock or LLM
call. Byte-identical inputs give byte-identical outputs, which is the
per-conversation prompt-cache invariant.

NOT ported (side-effecting / not pure): ``attempt_facts`` and every
``record_*`` / ``restore_*`` / ``cache_window`` / ``*_payload`` helper (they read
``time.time()``, agents, stores or config), and ``render_prompt_cache_line``
(``time.strftime`` + i18n). ``route_ttl_ceiling`` is injected rather than read.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_prompt_cache_ttl_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.prompt_cache_clock as pcc  # noqa: E402
from agent.prompt_cache_clock import (  # noqa: E402
    STORAGE_UNAVAILABLE,
    TTL_SECONDS,
    CacheEvent,
    CacheWindow,
    _confidence,
    _duration,
    _ends,
    _fold_coverage,
    _invalid_reason,
    _is_gpt_56_plus,
    _refresh_openai,
    _refresh_restart,
    _saved_route_changed,
    _written_tiers,
    _Ctx,
    _RULES,
    _Verdict,
    cache_certainly_cold,
    cache_certainly_warm,
    classify_route,
)

OUT = _REPO / "migration" / "fixtures" / "prompt_cache_ttl.json"

# The real classify_route calls the module-global route_ttl_ceiling (a config/profile
# read). Replace it with an injected, per-case fact so the REAL classify_route body
# runs unmodified. _expected() sets this before each call.
_INJECTED_CEILING: str | None = None


def _injected_route_ttl_ceiling(provider: str, base_url: str = "") -> str | None:
    return _INJECTED_CEILING


pcc.route_ttl_ceiling = _injected_route_ttl_ceiling

# Keep the rule table present so a missing key is a hard failure, never a silent skip.
assert set(_RULES) == {
    "route_ceiling",
    "anthropic_native",
    "openrouter_claude",
    "anthropic_gateway",
    "openai_ttl",
    "openai_retention",
    "implicit",
}
assert TTL_SECONDS == {"5m": 300, "30m": 1800, "1h": 3600, "12h": 43200}


# ---- tiny fact constructors (mirrored as from_value() in Rust) ----------------


def verdict(
    tiers=(),
    confidence="proven",
    reason="anthropic_usage_split",
    tier=None,
    estimate_seconds=None,
):
    return {
        "tiers": list(tiers),
        "confidence": confidence,
        "reason": reason,
        "tier": tier,
        "estimate_seconds": estimate_seconds,
    }


def event(**overrides):
    base = {
        "route": ["anthropic", "https://api.anthropic.com/v1", "claude-sonnet-4-6"],
        "destination": ["anthropic", "https://api.anthropic.com/v1", "claude-sonnet-4-6"],
        "route_class": "anthropic_native",
        "requested_ttl": "5m",
        "sent_at": 1000.0,
        "read_tokens": 1,
        "write_tokens": 0,
        "tier": "5m",
        "confidence": "proven",
        "reason": "anthropic_usage_split",
        "coverage": [["5m", 1300.0]],
        "guaranteed_until": 1300.0,
        "estimated_until": 1300.0,
        "session_id": "sess-1",
        "generation": 3,
    }
    base.update(overrides)
    return base


def window(**overrides):
    base = {
        "guaranteed_until": 1300.0,
        "estimated_until": 1300.0,
        "tier": "5m",
        "confidence": "proven",
        "reason": "anthropic_usage_split",
        "refreshed_at": 1000.0,
        "coverage": [["5m", 1300.0]],
    }
    base.update(overrides)
    return base


def _pairs(d: dict) -> list[list]:
    """A coverage/TTL map as deterministic [key, value] pairs sorted by key."""
    return [[key, d[key]] for key in sorted(d)]


def base_case(name: str) -> dict:
    return {
        "name": name,
        "route": {
            "provider": "anthropic",
            "base_url": "https://api.anthropic.com/v1",
            "api_mode": "anthropic_messages",
            "model": "claude-sonnet-4-6",
        },
        "route_ceiling": None,
        "has_markers": True,
        "retention": None,
        "ctx": {
            "route_class": "anthropic_native",
            "requested_ttl": "5m",
            "retention": None,
            "write_tiers": [["5m", 100]],
            "write_tokens": 100,
            "ceiling": None,
        },
        "refresh": {"deadline": 1300.0, "tier": "5m", "at": 1000.0},
        "fold": {
            "previous": event(),
            "verdict": verdict(),
            "route_class": "anthropic_native",
            "at": 1000.0,
            "read": 1,
            "write": 0,
        },
        "ends": {"coverage": [["5m", 1300.0]], "verdict": verdict(), "at": 1000.0},
        "conf": {"verdict": verdict(), "previous": event(), "carried": True, "write": 0},
        "invalid": {
            "event": event(),
            "session_id": "sess-1",
            "generation": 3,
            "route": ["anthropic", "https://api.anthropic.com/v1", "claude-sonnet-4-6"],
        },
        "saved": {
            "event": event(),
            "saved": ["anthropic", "https://api.anthropic.com/v1", "claude-sonnet-4-6"],
        },
        "win": {"window": window(), "now": 1100.0},
        "duration": 3661.0,
    }


def mk(name: str, **overrides) -> dict:
    case = base_case(name)
    for key, value in overrides.items():
        if isinstance(value, dict) and key in case and isinstance(case[key], dict):
            case[key] = {**case[key], **value}
        else:
            case[key] = value
    return case


# ---- reconstruct the real dataclasses from the injected literal facts ---------


def _verdict_from(d: dict) -> _Verdict:
    return _Verdict(
        tuple(d["tiers"]),
        d["confidence"],
        d["reason"],
        d["tier"],
        d["estimate_seconds"],
    )


def _verdict_to(v: _Verdict) -> dict:
    return {
        "tiers": list(v.tiers),
        "confidence": v.confidence,
        "reason": v.reason,
        "tier": v.tier,
        "estimate_seconds": v.estimate_seconds,
    }


def _event_from(d: dict | None) -> CacheEvent | None:
    if d is None:
        return None
    return CacheEvent(
        route=tuple(d["route"]),
        destination=tuple(d["destination"]),
        route_class=d["route_class"],
        requested_ttl=d["requested_ttl"],
        sent_at=d["sent_at"],
        read_tokens=d["read_tokens"],
        write_tokens=d["write_tokens"],
        tier=d["tier"],
        confidence=d["confidence"],
        reason=d["reason"],
        coverage=dict(d.get("coverage") or []),
        guaranteed_until=d.get("guaranteed_until"),
        estimated_until=d.get("estimated_until"),
        session_id=d.get("session_id", ""),
        generation=d.get("generation"),
    )


def _window_from(d: dict | None) -> CacheWindow | None:
    if d is None:
        return None
    return CacheWindow(
        d["guaranteed_until"],
        d["estimated_until"],
        d["tier"],
        d["confidence"],
        d["reason"],
        d.get("refreshed_at"),
        dict(d.get("coverage") or []),
    )


# ---- deterministic cases -----------------------------------------------------


CASES = [
    mk(
        "anthropic_native_proven",
        ctx={
            "route_class": "anthropic_native",
            "write_tiers": [["5m", 120], ["1h", 40]],
        },
        win={"window": window(estimated_until=1300.0), "now": 1100.0},
        duration=30.0,
    ),
    mk(
        "anthropic_native_declared_no_write",
        ctx={"route_class": "anthropic_native", "write_tiers": [], "write_tokens": 0},
        win={"window": window(confidence="proven"), "now": 1400.0},
        duration=90.0,
    ),
    mk(
        "route_ceiling_clamps_1h_to_5m",
        route_ceiling="5m",
        ctx={
            "route_class": "route_ceiling",
            "requested_ttl": "1h",
            "ceiling": "5m",
        },
        saved={"event": event(), "saved": ["custom", "https://api.anthropic.com/v1", "claude-sonnet-4-6"]},
        duration=3600.0,
    ),
    mk(
        "openrouter_claude_declared",
        route={
            "provider": "openrouter",
            "base_url": "https://openrouter.ai/api/v1",
            "api_mode": "anthropic_messages",
            "model": "anthropic/claude-sonnet-4-6",
        },
        ctx={"route_class": "openrouter_claude", "requested_ttl": "1h"},
        win={"window": window(confidence="unknown", reason="route_changed"), "now": 2000.0},
        duration=3661.0,
    ),
    mk(
        "anthropic_gateway_requested_5m",
        route={
            "provider": "minimax",
            "base_url": "https://api.minimaxi.com/v1",
            "api_mode": "anthropic_messages",
            "model": "minimax-m3",
        },
        ctx={"route_class": "anthropic_gateway", "requested_ttl": "5m"},
        duration=-5.0,
    ),
    mk(
        "anthropic_gateway_1h_untrusted",
        route={
            "provider": "minimax",
            "base_url": "https://api.minimaxi.com/v1",
            "api_mode": "anthropic_messages",
            "model": "minimax-m3",
        },
        ctx={"route_class": "anthropic_gateway", "requested_ttl": "1h"},
        duration=59.0,
    ),
    mk(
        "openai_ttl_write_proven_30m",
        route={
            "provider": "openai",
            "base_url": "https://api.openai.com/v1",
            "api_mode": "codex_responses",
            "model": "gpt-5.6",
        },
        has_markers=False,
        ctx={
            "route_class": "openai_ttl",
            "requested_ttl": "30m",
            "write_tiers": [["30m", 900]],
            "write_tokens": 900,
        },
        ends={
            "coverage": [["30m", 2800.0]],
            "verdict": verdict(tiers=["30m"], reason="openai_write_tier", estimate_seconds=86400),
            "at": 1000.0,
        },
        duration=3601.0,
    ),
    mk(
        "openai_ttl_read_floor_30m",
        route={
            "provider": "openai",
            "base_url": "https://api.openai.com/v1",
            "api_mode": "codex_responses",
            "model": "gpt-6.2-astra",
        },
        has_markers=False,
        ctx={"route_class": "openai_ttl", "write_tiers": [], "write_tokens": 0},
        duration=1800.0,
    ),
    mk(
        "openai_ttl_min_lifetime_12h",
        route={
            "provider": "openai",
            "base_url": "https://api.openai.com/v1",
            "api_mode": "codex_responses",
            "model": "gpt-5.6",
        },
        has_markers=False,
        ctx={"route_class": "openai_ttl", "requested_ttl": "12h", "write_tiers": []},
        duration=7322.0,
    ),
    mk(
        "openai_retention_in_memory",
        route={
            "provider": "openai",
            "base_url": "https://api.openai.com/v1",
            "api_mode": "chat_completions",
            "model": "gpt-5",
        },
        has_markers=False,
        retention="in_memory",
        ctx={"route_class": "openai_retention", "requested_ttl": None, "retention": "in_memory"},
        win={"window": window(guaranteed_until=None, estimated_until=4600.0, confidence="assumed", reason="openai_in_memory"), "now": 5000.0},
        duration=0.0,
    ),
    mk(
        "openai_retention_24h",
        route={
            "provider": "openai",
            "base_url": "https://chatgpt.com",
            "api_mode": "chat_completions",
            "model": "gpt-5",
        },
        has_markers=False,
        retention="24h",
        ctx={"route_class": "openai_retention", "retention": "24h"},
        duration=86399.0,
    ),
    mk(
        "implicit_cache_unknown",
        route={
            "provider": "unknown-provider",
            "base_url": "https://llm.example.com/v1",
            "api_mode": "chat_completions",
            "model": "mystery-model",
        },
        has_markers=False,
        ctx={"route_class": "implicit"},
        duration=86400.0,
    ),
    mk(
        "fold_restart_refreshes_live_tiers",
        fold={
            "previous": event(coverage=[["5m", 1300.0], ["1h", 4900.0]]),
            "verdict": verdict(tiers=["5m"], reason="anthropic_usage_split"),
            "route_class": "anthropic_native",
            "at": 1000.0,
            "read": 1,
            "write": 0,
        },
        # now between guaranteed and estimated: MAY still be warm, neither certainly.
        win={"window": window(guaranteed_until=1300.0, estimated_until=1600.0), "now": 1400.0},
    ),
    mk(
        "fold_drops_expired_tier_then_adds",
        fold={
            "previous": event(coverage=[["5m", 900.0]]),
            "verdict": verdict(tiers=["5m"], reason="anthropic_requested", confidence="declared"),
            "route_class": "anthropic_native",
            "at": 1000.0,
            "read": 1,
            "write": 1,
        },
        conf={"verdict": verdict(confidence="declared", reason="anthropic_requested"), "previous": event(), "carried": False, "write": 1},
    ),
    mk(
        "fold_openai_max_floor_keeps_long_deadline",
        fold={
            "previous": event(
                route=["openai", "https://api.openai.com/v1", "gpt-5.6"],
                destination=["openai", "https://api.openai.com/v1", "gpt-5.6"],
                route_class="openai_ttl",
                coverage=[["30m", 2000.0], ["12h", 50000.0]],
            ),
            "verdict": verdict(tiers=["30m"], reason="openai_write_tier", estimate_seconds=86400),
            "route_class": "openai_ttl",
            "at": 1000.0,
            "read": 1,
            "write": 0,
        },
    ),
    mk(
        "fold_implicit_has_no_coverage",
        fold={
            "previous": event(coverage=[["5m", 1300.0]]),
            "verdict": verdict(tiers=[], confidence="unknown", reason="implicit_cache"),
            "route_class": "implicit",
            "at": 1000.0,
            "read": 1,
            "write": 0,
        },
    ),
    mk(
        "fold_duplicate_tier_keeps_earlier_deadline",
        fold={
            "previous": event(coverage=[["5m", 1600.0]]),
            "verdict": verdict(tiers=["5m"], reason="anthropic_usage_split"),
            "route_class": "anthropic_native",
            "at": 1000.0,
            "read": 1,
            "write": 1,
        },
        conf={"verdict": verdict(confidence="declared", reason="anthropic_requested"), "previous": event(), "carried": True, "write": 1},
    ),
    mk(
        "ends_with_estimate_is_retention_ceiling",
        ends={
            "coverage": [["5m", 1300.0], ["1h", 4600.0]],
            "verdict": verdict(tiers=["5m"], reason="openai_write_tier", estimate_seconds=86400),
            "at": 1000.0,
        },
    ),
    mk(
        "ends_without_estimate_uses_latest_tier",
        ends={
            "coverage": [["5m", 1300.0], ["1h", 4600.0]],
            "verdict": verdict(tiers=["5m"], reason="anthropic_usage_split"),
            "at": 1000.0,
        },
    ),
    mk(
        "confidence_pure_read_keeps_previous_proof",
        conf={
            "verdict": verdict(confidence="declared", reason="anthropic_requested"),
            "previous": event(confidence="proven", reason="anthropic_usage_split"),
            "carried": True,
            "write": 0,
        },
    ),
    mk(
        "confidence_write_on_carried_is_weaker",
        conf={
            "verdict": verdict(confidence="declared", reason="anthropic_requested"),
            "previous": event(confidence="proven", reason="anthropic_usage_split"),
            "carried": True,
            "write": 1,
        },
    ),
    mk(
        "invalid_session_rotated",
        invalid={
            "event": event(session_id="old-session"),
            "session_id": "new-session",
            "generation": 3,
            "route": ["anthropic", "https://api.anthropic.com/v1", "claude-sonnet-4-6"],
        },
    ),
    mk(
        "invalid_storage_unavailable",
        invalid={"event": event(generation=STORAGE_UNAVAILABLE), "session_id": "sess-1", "generation": 3, "route": None},
    ),
    mk(
        "invalid_compacted_on_generation_change",
        invalid={"event": event(generation=2), "session_id": "sess-1", "generation": 3, "route": None},
    ),
    mk(
        "invalid_route_changed",
        invalid={
            "event": event(),
            "session_id": "sess-1",
            "generation": 3,
            "route": ["anthropic", "https://api.anthropic.com/v1", "claude-opus-5"],
        },
        saved={"event": event(), "saved": ["anthropic", "https://api.anthropic.com/v1", "claude-opus-5"]},
    ),
]


# ---- expected outputs (computed by the REAL imported Python helpers) ----------


def _expected(case: dict) -> dict:
    global _INJECTED_CEILING
    _INJECTED_CEILING = case["route_ceiling"]

    route = case["route"]
    is_gpt = _is_gpt_56_plus(route["model"])
    route_class = classify_route(
        provider=route["provider"],
        base_url=route["base_url"],
        api_mode=route["api_mode"],
        model=route["model"],
        has_markers=case["has_markers"],
        retention=case["retention"],
    )

    c = case["ctx"]
    ctx = _Ctx(
        route_class=c["route_class"],
        requested_ttl=c["requested_ttl"],
        retention=c["retention"],
        write_tiers=dict(c["write_tiers"]),
        write_tokens=c["write_tokens"],
        ceiling=c["ceiling"],
    )
    rule_v = _RULES[ctx.route_class](ctx)

    refresh = case["refresh"]
    restart = _refresh_restart(refresh["deadline"], refresh["tier"], refresh["at"])
    openai_refresh = _refresh_openai(refresh["deadline"], refresh["tier"], refresh["at"])

    fold = case["fold"]
    coverage, carried = _fold_coverage(
        _event_from(fold["previous"]),
        _verdict_from(fold["verdict"]),
        fold["route_class"],
        fold["at"],
        fold["read"],
        fold["write"],
    )

    ends = case["ends"]
    guaranteed, estimated = _ends(
        dict(ends["coverage"]),
        _verdict_from(ends["verdict"]),
        ends["at"],
    )

    conf = case["conf"]
    confidence, reason = _confidence(
        _verdict_from(conf["verdict"]),
        _event_from(conf["previous"]),
        conf["carried"],
        conf["write"],
    )

    inv = case["invalid"]
    invalid = _invalid_reason(
        _event_from(inv["event"]),
        session_id=inv["session_id"],
        generation=inv["generation"],
        route=tuple(inv["route"]) if inv["route"] is not None else None,
    )

    saved = case["saved"]
    saved_changed = _saved_route_changed(
        _event_from(saved["event"]),
        tuple(saved["saved"]),
    )

    win = case["win"]
    window_obj = _window_from(win["window"])
    warm = cache_certainly_warm(window_obj, now=win["now"])
    cold = cache_certainly_cold(window_obj, now=win["now"])

    return {
        "is_gpt_56_plus": is_gpt,
        "classify_route": route_class,
        "written_tiers": list(_written_tiers(dict(c["write_tiers"]))),
        "rule_verdict": _verdict_to(rule_v),
        "refresh_restart": restart,
        "refresh_openai": openai_refresh,
        "fold_coverage": {"coverage": _pairs(coverage), "carried": carried},
        "ends": {"guaranteed": guaranteed, "estimated": estimated},
        "confidence": {"confidence": confidence, "reason": reason},
        "invalid_reason": invalid,
        "saved_route_changed": saved_changed,
        "cache_certainly_warm": warm,
        "cache_certainly_cold": cold,
        "duration": _duration(case["duration"]),
    }


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    cases = []
    for case in CASES:
        cases.append({**copy.deepcopy(case), "expected": _expected(case)})
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
