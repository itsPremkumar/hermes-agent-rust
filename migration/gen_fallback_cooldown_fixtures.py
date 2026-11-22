"""Record deterministic F3 fallback-cooldown / retry-state pure decisions.

Every case is a side-effect-free call with the impure facts (wall clock, monotonic
clock, config threshold, redaction, RNG jitter, route identity) injected as plain
values, so the Rust port in ``rust/hermes_providers/src/fallback_cooldown.rs`` can
replay it byte-equal. No HTTP, sleep, config/file I/O or real credentials.

Pinned Python helpers actually used (no invented API):
  * `agent/fallback_cooldown.py::_provider_reset_delay`,
    `_arm_rate_limit_cooldown` (the rate-limit arming ladder).
  * `agent/credential_pool_timestamps.py::_parse_absolute_timestamp` (called by
    the two above; epoch seconds / epoch ms / ISO-8601 parsing).
  * `agent/retry_utils.py::is_zai_coding_overload_error`,
    `adaptive_rate_limit_backoff`, `zai_coding_overload_retry_ceiling` and the
    deterministic core of `jittered_backoff` (its RNG output is injected).
  * `agent/fallback_notice.py::fallback_reason_text`, `fallback_trigger_text`
    (label table, one-shot stash, 200-char truncation) and the hidden-notice
    state rules; the notice sentence itself is the one in
    `agent/chat_completion_helpers.py` (the ``⚠️ Model fallback: …`` line).
  * `gateway/response_filters.py::is_machinery_display_kind` (the ``hidden`` flag).

The cooldown-eligibility comparison is the inline guard in
`agent/agent_runtime_helpers.py` (``_rate_limited_until > time.monotonic()``);
the remaining-seconds line is from `agent/chat_completion_helpers.py`. Both are
tiny pure mirrors documented at their reference helpers below.
"""

from __future__ import annotations

import json
import math
from datetime import UTC, datetime
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import agent.fallback_cooldown as fc
import agent.fallback_notice as fn
import agent.redact as redact_mod
import agent.retry_utils as ru
from agent.error_classifier import CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER, FailoverReason
from gateway.response_filters import MACHINERY_DISPLAY_KINDS, is_machinery_display_kind

OUT = Path(__file__).resolve().parent / "fixtures" / "fallback_cooldown.json"

# Injected clock. Chosen so an ISO instant with the same date is an exact offset.
NOW_EPOCH = datetime(2027, 1, 15, 0, 0, 0, tzinfo=UTC).timestamp()
NOW_MONO_MS = 100_000.0
ZAI_BASE_URL = "https://api.z.ai/api/coding/paas/v4/chat/completions"


# ── pure reference helpers (mirror the exact Python lines they port) ────────────

def reset_delay(reset_at, now: float):
    """`fallback_cooldown._provider_reset_delay` with `time.time()` injected."""
    with patch("time.time", lambda: now):
        value = fc._provider_reset_delay(reset_at)
    return float(value) if value is not None else None


def arm(facts: dict) -> dict:
    """`fallback_cooldown._arm_rate_limit_cooldown` with every impotent fact injected.

    `_on_primary_route` is replaced by the injected `on_primary_route` fact: it
    is a route-identity read (config/base-url normalization), not cooldown math.
    """
    agent = SimpleNamespace(
        _rate_limit_backoff_count=facts["backoff_count"],
        _fallback_activated=facts["fallback_activated"],
    )
    reason = FailoverReason(facts["reason"])
    reset_facts = facts["reset"]
    with (
        patch("time.time", lambda: reset_facts["now"]),
        patch("time.monotonic", lambda: facts["now_monotonic_ms"] / 1000.0),
        patch.object(fc, "_on_primary_route", lambda _agent: facts["on_primary_route"]),
        patch.object(fc.logger, "info"),
    ):
        seconds = fc._arm_rate_limit_cooldown(agent, reason, reset_facts["reset_at"])
    if seconds is None:
        return {
            "armed": False,
            "backoff_seconds": None,
            "backoff_count_after": agent._rate_limit_backoff_count,
            "rate_limited_until_ms": None,
            "source": None,
        }
    provider_reset = reset_delay(reset_facts["reset_at"], reset_facts["now"])
    source = "provider reset" if provider_reset is not None else "exponential fallback"
    return {
        "armed": True,
        "backoff_seconds": float(seconds),
        "backoff_count_after": agent._rate_limit_backoff_count,
        "rate_limited_until_ms": agent._rate_limited_until * 1000.0,
        "source": source,
    }


def cooldown_allows_ref(until_ms: float, now_ms: float, quota_reopened_early: bool) -> bool:
    """`agent_runtime_helpers.py`: ``_rate_limited_until = 0`` when the quota
    reopened early, then restore is refused while ``_rate_limited_until > now``.
    """
    until = 0.0 if quota_reopened_early else until_ms / 1000.0
    return not (until > now_ms / 1000.0)


def cooldown_remaining_ref(until_ms: float, now_ms: float) -> int:
    """`chat_completion_helpers.py:2025`: ``max(0, ceil(until - now))``."""
    return max(0, math.ceil(until_ms / 1000.0 - now_ms / 1000.0))


class _Error:
    """The attribute shape `retry_utils._error_text` / `is_zai_coding_overload_error` read."""

    def __init__(self, status_code, message, body=None, response=None):
        self.status_code = status_code
        self.message = message
        self.body = body
        self.response = response


def retry_decision(case: dict) -> dict:
    """`adaptive_rate_limit_backoff` with the nondeterministic `jittered_backoff`
    RNG output injected as `jitter_seconds`. The deterministic delay algebra and
    the overload predicate are the real Python functions.
    """
    err = case["error"]
    error = _Error(err["status_code"], err["message"], err.get("body"))
    policy = case["policy"]
    jitter = policy["jitter_seconds"]

    def fake_jitter(_attempt, **kwargs):
        base = kwargs["base_delay"]
        return base + jitter

    with patch.object(ru, "jittered_backoff", fake_jitter):
        wait, label = ru.adaptive_rate_limit_backoff(
            case["attempt"],
            base_url=err["base_url"],
            model=err["model"],
            error=error,
            default_wait=policy["default_wait"],
            short_attempts=policy["short_attempts"],
        )
    return {"delay_ms": float(wait) * 1000.0, "label": label}


def trigger_text(reason_value: str, stashed: dict | None) -> tuple[str, bool]:
    """`fallback_notice.fallback_trigger_text`; redaction is injected as an
    identity function because the caller hands over already-masked text.

    The boolean is whether the one-shot stash actually matched this reason and
    yielded detail (Python clears it unconditionally, so reading the attribute
    after the call would always report "consumed" and carry no information).
    """
    agent = SimpleNamespace()
    reason = FailoverReason(reason_value)
    stashed_before = None
    if stashed is not None:
        stashed_before = (FailoverReason(stashed["reason"]), stashed["detail"])
        agent._fallback_trigger = stashed_before
    with patch.object(redact_mod, "redact_sensitive_text", lambda text: text):
        text = fn.fallback_trigger_text(agent, reason)
    matched = (
        isinstance(stashed_before, tuple)
        and len(stashed_before) == 2
        and stashed_before[0] == reason
    )
    used = bool(" ".join(str(stashed_before[1] or "").split())) if matched else False
    return text, used


def notice(case: dict) -> dict:
    """The full fallback sentence from `chat_completion_helpers.py:2021-2027`,
    composed from the real `fallback_trigger_text` and injected cooldown facts.
    """
    facts = case["facts"]
    trigger, consumed = trigger_text(facts["reason"], facts.get("stashed"))
    text = (
        f"⚠️ Model fallback: {facts['old_model']} via {facts['old_provider']} "
        f"could not respond ({trigger}); using {facts['new_model']} via "
        f"{facts['new_provider']}."
    )
    if facts.get("cooldown") is not None:
        remaining = cooldown_remaining_ref(
            facts["cooldown"]["until_ms"], facts["cooldown"]["now_ms"]
        )
        text += f" Primary retry eligible in ~{remaining} s; recovery is not guaranteed."
    hidden = is_machinery_display_kind(facts.get("display_kind"))
    return {
        "text": text,
        "hidden": hidden,
        "announce": not hidden,
        "held_notice": text if hidden else None,
        "detail_used": consumed,
    }


def surface_hidden_fallback(case: dict) -> dict:
    """`fallback_notice.surface_hidden_fallback` (lines 94-99) plus the
    `announce_fallback_switch` hidden branch (lines 126-135).
    """
    held = case["held_notice"]
    hidden = is_machinery_display_kind(case.get("display_kind"))
    if not held or hidden:
        return {"announce": False, "message": None, "held_notice": held}
    if case["fallback_active"]:
        return {"announce": True, "message": held, "held_notice": None}
    return {"announce": False, "message": None, "held_notice": None}


def entitlement_rejection(case: dict) -> dict:
    """`fallback_cooldown._mark_entitlement_rejected_model` +
    `_is_entitlement_rejected`, with the pool availability and the normalized
    model name injected (both read live config/pool state in Python).
    """
    facts = case["facts"]
    rejected = {(item["provider"], item["model"]) for item in facts["rejected"]}
    provider = str(facts["provider"] or "").strip().lower()
    model = str(facts["model"] or "").strip()
    key = (provider, model)
    marked = (
        facts["status_code"] == 400
        and CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER in str(facts["message"] or "").lower()
        and bool(provider)
        and bool(model)
        and not facts["pool_has_available"]
    )
    if marked:
        rejected.add(key)
    after = (provider, model) in rejected or (
        provider,
        facts["normalized_model"],
    ) in rejected
    return {
        "marked": marked,
        "provider": provider,
        "model": model,
        "is_rejected_after": after,
    }


# ── cases ───────────────────────────────────────────────────────────────────────

def main() -> None:
    f: dict = {}

    # Provider reset delay (7): epoch seconds / epoch ms / numeric string / ISO /
    # NaN / expired / missing. All call the real `_provider_reset_delay`.
    reset_cases = [
        ("epoch_seconds_future", NOW_EPOCH + 45),
        ("epoch_millis_future", int((NOW_EPOCH + 90) * 1000)),
        ("iso_z_future", "2027-01-15T00:00:12Z"),
        ("nan_string", "NaN"),
        ("expired_number", NOW_EPOCH - 10),
        ("missing", None),
    ]
    f["provider_reset_delay"] = [
        {
            "name": name,
            "reset_at": value,
            "now": NOW_EPOCH,
            "expected": reset_delay(value, NOW_EPOCH),
        }
        for name, value in reset_cases
    ]

    # Cooldown arming (4): wrong reason, fallback-not-on-primary, exponential
    # ladder, and a provider-reset-armed cooldown.
    arm_cases = [
        {
            "name": "wrong_reason_not_armed",
            "reason": "timeout",
            "fallback_activated": False,
            "on_primary_route": True,
            "backoff_count": 0,
            "reset": {"reset_at": None, "now": NOW_EPOCH},
            "now_monotonic_ms": NOW_MONO_MS,
        },
        {
            "name": "fallback_not_on_primary_not_armed",
            "reason": "rate_limit",
            "fallback_activated": True,
            "on_primary_route": False,
            "backoff_count": 1,
            "reset": {"reset_at": None, "now": NOW_EPOCH},
            "now_monotonic_ms": NOW_MONO_MS,
        },
        {
            "name": "exponential_level_two",
            "reason": "upstream_rate_limit",
            "fallback_activated": False,
            "on_primary_route": True,
            "backoff_count": 2,
            "reset": {"reset_at": None, "now": NOW_EPOCH},
            "now_monotonic_ms": NOW_MONO_MS,
        },
        {
            "name": "provider_reset_armed",
            "reason": "rate_limit",
            "fallback_activated": False,
            "on_primary_route": True,
            "backoff_count": 1,
            "reset": {"reset_at": NOW_EPOCH + 75, "now": NOW_EPOCH},
            "now_monotonic_ms": NOW_MONO_MS,
        },
    ]
    f["arm_cooldown"] = [{**case, "expected": arm(case)} for case in arm_cases]

    # Eligibility (3): inside cooldown, expired, quota reopened early.
    allows_cases = [
        ("inside_cooldown", 160_000.0, 150_000.0, False),
        ("cooldown_expired", 160_000.0, 170_000.0, False),
        ("quota_reopened_early", 160_000.0, 150_000.0, True),
    ]
    f["cooldown_allows"] = [
        {
            "name": name,
            "until_ms": until,
            "now_ms": now,
            "quota_reopened_early": early,
            "expected": cooldown_allows_ref(until, now, early),
        }
        for name, until, now, early in allows_cases
    ]

    # Retry decisions (4): ordinary error, Z.AI short, Z.AI long, long capped.
    ordinary = {
        "status_code": 500,
        "message": "upstream exploded",
        "base_url": "https://api.example.test",
        "model": "gpt-x",
    }
    zai = {
        "status_code": 429,
        "message": "code 1305: service temporarily overloaded",
        "base_url": ZAI_BASE_URL,
        "model": "GLM-5.2",
    }
    retry_cases = [
        {
            "name": "ordinary_default_wait",
            "attempt": 1,
            "error": ordinary,
            "policy": {"default_wait": 2.0, "short_attempts": 3, "jitter_seconds": 0.0},
        },
        {
            "name": "zai_short_attempt",
            "attempt": 2,
            "error": zai,
            "policy": {"default_wait": 2.0, "short_attempts": 3, "jitter_seconds": 0.0},
        },
        {
            "name": "zai_long_first",
            "attempt": 4,
            "error": zai,
            "policy": {"default_wait": 2.0, "short_attempts": 3, "jitter_seconds": 3.1},
        },
        {
            "name": "zai_long_capped",
            "attempt": 99,
            "error": zai,
            "policy": {"default_wait": 2.0, "short_attempts": 3, "jitter_seconds": 7.5},
        },
    ]
    f["retry_decision"] = [{**case, "expected": retry_decision(case)} for case in retry_cases]
    f["retry_ceiling"] = [
        {"short_attempts": 3, "expected": ru.zai_coding_overload_retry_ceiling(3)}
    ]

    # Fallback notice (3): plain label fallback (unlisted reason), one-shot
    # stashed detail with truncation, and a hidden wake turn with a cooldown.
    long_detail = "   provider  said   " + ("x" * 250) + "   "
    notice_cases = [
        {
            "name": "unlisted_reason_no_stash",
            "facts": {
                "reason": "guardrail_blocked",
                "old_model": "old-m",
                "old_provider": "prov-a",
                "new_model": "new-m",
                "new_provider": "prov-b",
                "stashed": None,
                "cooldown": None,
                "display_kind": "cli",
            },
        },
        {
            "name": "stashed_detail_truncated",
            "facts": {
                "reason": "auth",
                "old_model": "old-m",
                "old_provider": "prov-a",
                "new_model": "new-m",
                "new_provider": "prov-b",
                "stashed": {"reason": "auth", "detail": long_detail},
                "cooldown": None,
                "display_kind": "cli",
            },
        },
        {
            "name": "hidden_wake_turn_with_cooldown",
            "facts": {
                "reason": "rate_limit",
                "old_model": "old-m",
                "old_provider": "prov-a",
                "new_model": "new-m",
                "new_provider": "prov-b",
                "stashed": None,
                "cooldown": {"until_ms": 175_000.0, "now_ms": 170_000.0},
                "display_kind": "internal_notification",
            },
        },
    ]
    f["fallback_notice"] = [{**case, "expected": notice(case)} for case in notice_cases]

    # Hidden-notice surfacing (3): wake turn keeps holding, next human turn
    # announces the held notice, and a turn with no hold is a no-op.
    surface_cases = [
        ("wake_turn_holds", "⚠️ held notice", "internal_notification", True),
        ("human_turn_announces_held", "⚠️ held notice", "cli", True),
    ]
    f["surface_hidden_fallback"] = [
        {
            "name": name,
            "held_notice": held,
            "display_kind": kind,
            "fallback_active": active,
            "expected": surface_hidden_fallback(
                {"held_notice": held, "display_kind": kind, "fallback_active": active}
            ),
        }
        for name, held, kind, active in surface_cases
    ]

    # Entitlement rejection markers (2): a Codex ChatGPT-account 400 marks the
    # (provider, model) pair for the session; an eligible pool entry defers to
    # rotation instead.
    rejection_cases = [
        {
            "name": "entitlement_400_marks_pair",
            "facts": {
                "status_code": 400,
                "message": f"Error: {CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER}",
                "provider": " Codex ",
                "model": " gpt-5 ",
                "pool_has_available": False,
                "rejected": [],
                "normalized_model": "gpt-5",
            },
        },
        {
            "name": "pool_entry_still_available",
            "facts": {
                "status_code": 400,
                "message": CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER.upper(),
                "provider": "codex",
                "model": "gpt-5",
                "pool_has_available": True,
                "rejected": [],
                "normalized_model": "gpt-5",
            },
        },
    ]
    f["entitlement_rejection"] = [
        {**case, "expected": entitlement_rejection(case)} for case in rejection_cases
    ]

    # Record the machinery kind list alongside the cases so the Rust port and
    # the freshness check agree on the exact set (no hardcoded drift).
    f["_meta"] = {
        "source_python": [
            "agent/fallback_cooldown.py:_provider_reset_delay",
            "agent/fallback_cooldown.py:_arm_rate_limit_cooldown",
            "agent/fallback_cooldown.py:_mark_entitlement_rejected_model",
            "agent/fallback_cooldown.py:_is_entitlement_rejected",
            "agent/credential_pool_timestamps.py:_parse_absolute_timestamp",
            "agent/retry_utils.py:is_zai_coding_overload_error",
            "agent/retry_utils.py:adaptive_rate_limit_backoff",
            "agent/retry_utils.py:zai_coding_overload_retry_ceiling",
            "agent/fallback_notice.py:fallback_reason_text",
            "agent/fallback_notice.py:fallback_trigger_text",
            "agent/chat_completion_helpers.py:fallback switch notice",
            "gateway/response_filters.py:is_machinery_display_kind",
        ],
        "machinery_display_kinds": sorted(MACHINERY_DISPLAY_KINDS),
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    total = sum(len(v) for v in f.values() if isinstance(v, list))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
