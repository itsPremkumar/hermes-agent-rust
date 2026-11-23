"""Record deterministic API-error recovery decisions from the pinned Python.

F4-Loop / Loop-B port of the CPU-bound decision layer of ``agent/turn_api_error.py``: the
recover/retry/abort verdicts and the classification that feeds them. The REAL Python helpers
used here (with source citations) are imported and *executed* on injected facts:

* ``agent/turn_api_error.py`` — ``_is_local_validation_error`` (:242-255).
* ``agent/api_error_summary.py`` — ``is_provider_stream_parse_error`` (:37-40), reached through
  the real ``_is_local_validation_error`` and recorded as an injected fact for Rust.
* ``agent/error_classifier.py`` — ``RETRYABLE_CLIENT_REASONS`` (:897-901), ``FailoverReason`` (:35-69).
* ``agent/route_verdicts.py`` — ``route_visit`` (:70-73).

There is no Python helper literally named ``is_client_error``, ``attempts_made``,
``settle_retry_count``, ``fallback_eligible`` or ``settle_action``: each is the pure slice of the
real ``settle_unrecovered_error`` body (`:271-444`), inlined here with the same rules (every side
effect — spinner, hooks, credential refresh, fallback activation, sleep, result construction — is
replaced by an injected outcome fact) rather than inventing a new rule. The Rust replay is
``rust/hermes_core/tests/api_error_recovery_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_api_error_recovery_fixtures.py
"""

from __future__ import annotations

import json
import ssl
import sys
from pathlib import Path
from types import SimpleNamespace

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.api_error_summary import is_provider_stream_parse_error as real_stream_parse
from agent.error_classifier import RETRYABLE_CLIENT_REASONS, FailoverReason
from agent.route_verdicts import route_visit as real_route_visit
from agent.turn_api_error import _is_local_validation_error as real_is_local_validation_error

OUT = _REPO / "migration" / "fixtures" / "api_error_recovery.json"


# ---- injected-fact adapters over the REAL helpers --------------------------


def _real_exception(kind: str, message: str) -> BaseException:
    """Build the real exception family named by ``kind`` (the `isinstance` checks at :248-250)."""
    return {
        "value": lambda: ValueError(message),
        "type": lambda: TypeError(message),
        "unicode": lambda: UnicodeEncodeError("ascii", message, 0, 1, "ordinal not in range(128)"),
        "json": lambda: json.JSONDecodeError(message, "doc", 0),
        "ssl": lambda: ssl.SSLError(message),
        "other": lambda: RuntimeError(message),
    }[kind]()


def _derived(facts: dict) -> dict:
    """The two Python reads the Rust side cannot make itself (real exception type/text)."""
    exc = _real_exception(facts["error_kind"], facts["error_message"])
    return {
        "error_text_lower": str(exc).lower(),
        "provider_stream_parse_error": real_stream_parse(exc),
    }


# ---- inlined pure decision slices of settle_unrecovered_error --------------


def _expected(facts: dict) -> dict:
    exc = _real_exception(facts["error_kind"], facts["error_message"])
    assert str(exc).lower() == facts["error_text_lower"]
    assert real_stream_parse(exc) is facts["provider_stream_parse_error"]

    local = real_is_local_validation_error(exc)
    classified = SimpleNamespace(
        reason=FailoverReason(facts["classified_reason"]),
        retryable=facts["classified_retryable"],
        should_compress=facts["classified_should_compress"],
        should_fallback=facts["classified_should_fallback"],
    )
    retry = SimpleNamespace(
        image_shrink_retry_attempted=facts["image_shrink_retry_attempted"],
        reasoning_mandatory_retry_visit=facts["reasoning_mandatory_retry_visit"],
    )
    visit = real_route_visit(SimpleNamespace(_route_visit=facts["route_visit"]))

    # turn_api_error.py:302-312.
    shrink_spent = classified.reason == FailoverReason.image_too_large and bool(
        getattr(retry, "image_shrink_retry_attempted", False)
    )
    reasoning_spent = (
        classified.reason == FailoverReason.reasoning_mandatory
        and getattr(retry, "reasoning_mandatory_retry_visit", None) == visit
    )
    # turn_api_error.py:313-322.
    client = (
        local
        or shrink_spent
        or reasoning_spent
        or (
            not classified.retryable
            and not classified.should_compress
            and classified.reason not in RETRYABLE_CLIENT_REASONS
        )
    ) and not facts["is_context_length_error"]
    # turn_api_error.py:351-352.
    unclassified_local = local and classified.reason == FailoverReason.unknown
    fallback_ok = bool(
        classified.should_fallback or unclassified_local or shrink_spent or reasoning_spent
    )
    # turn_api_error.py:376.
    made = min(facts["retry_count"], facts["max_retries"])
    # turn_api_error.py:377-380 (only reached on the non-client path).
    bumped = (
        facts["max_retries"]
        if (
            facts["is_rate_limited"]
            and facts["retry_count"] < facts["max_retries"]
            and facts["free_tier_cooldown_ends_turn"]
        )
        else facts["retry_count"]
    )

    # turn_api_error.py:324-444 — branch order with side-effect outcomes injected.
    if client:
        if facts["stale_refresh_succeeded"]:  # :340-346
            verdict, rc, ca = "continue", 0, facts["compression_attempts"]
        elif (
            fallback_ok
            and facts["has_pending_fallback"]
            and facts["fallback_activation_succeeded"]
        ):  # :352-364
            verdict, rc, ca = "break", 0, 0
        else:  # :365-372
            verdict, rc, ca = "return", facts["retry_count"], facts["compression_attempts"]
    elif bumped >= facts["max_retries"]:  # :381
        if facts["primary_recovery_succeeded"]:  # :384-394
            verdict, rc, ca = "continue", 0, facts["compression_attempts"]
        elif facts["has_pending_fallback"] and facts["fallback_activation_succeeded"]:  # :395-403
            verdict, rc, ca = "break", 0, 0
        elif facts["ladder_action"] is not None:  # :406-414
            verdict = facts["ladder_action"]
            rc = 0 if verdict == "continue" else bumped
            ca = facts["compression_attempts"]
        else:  # :415-422
            verdict, rc, ca = "return", bumped, facts["compression_attempts"]
    elif facts["interrupted"]:  # :438-439
        verdict, rc, ca = "return", bumped, facts["compression_attempts"]
    elif facts["redirect_pending"]:  # :440-443
        verdict, rc, ca = "break", bumped, facts["compression_attempts"]
    else:  # :444
        verdict, rc, ca = "fallthrough", bumped, facts["compression_attempts"]

    return {
        "is_local_validation_error": local,
        "is_client_error": client,
        "retryable_client_reason": classified.reason in RETRYABLE_CLIENT_REASONS,
        "attempts_made": made,
        "settle_retry_count": bumped,
        "fallback_eligible": fallback_ok,
        "verdict": verdict,
        "retry_count": rc,
        "compression_attempts": ca,
    }


# ---- deterministic cases ---------------------------------------------------


def facts(
    name: str,
    error_kind: str = "value",
    error_message: str = "x",
    *,
    classified_reason: str = "unknown",
    classified_retryable: bool = True,
    classified_should_compress: bool = False,
    classified_should_fallback: bool = False,
    image_shrink_retry_attempted: bool = False,
    reasoning_mandatory_retry_visit: int | None = None,
    route_visit: int = 0,
    is_context_length_error: bool = False,
    retry_count: int = 1,
    max_retries: int = 3,
    compression_attempts: int = 0,
    is_rate_limited: bool = False,
    free_tier_cooldown_ends_turn: bool = False,
    stale_refresh_succeeded: bool = False,
    has_pending_fallback: bool = False,
    fallback_activation_succeeded: bool = False,
    primary_recovery_succeeded: bool = False,
    ladder_action: str | None = None,
    interrupted: bool = False,
    redirect_pending: bool = False,
) -> dict:
    source = {
        "error_kind": error_kind,
        "error_message": error_message,
        "classified_reason": classified_reason,
        "classified_retryable": classified_retryable,
        "classified_should_compress": classified_should_compress,
        "classified_should_fallback": classified_should_fallback,
        "image_shrink_retry_attempted": image_shrink_retry_attempted,
        "reasoning_mandatory_retry_visit": reasoning_mandatory_retry_visit,
        "route_visit": route_visit,
        "is_context_length_error": is_context_length_error,
        "retry_count": retry_count,
        "max_retries": max_retries,
        "compression_attempts": compression_attempts,
        "is_rate_limited": is_rate_limited,
        "free_tier_cooldown_ends_turn": free_tier_cooldown_ends_turn,
        "stale_refresh_succeeded": stale_refresh_succeeded,
        "has_pending_fallback": has_pending_fallback,
        "fallback_activation_succeeded": fallback_activation_succeeded,
        "primary_recovery_succeeded": primary_recovery_succeeded,
        "ladder_action": ladder_action,
        "interrupted": interrupted,
        "redirect_pending": redirect_pending,
    }
    return {"name": name, "facts": {**source, **_derived(source)}}


CASES = [
    # 1-2. Plain ValueError / TypeError are local validation errors (a terminal client error).
    facts("plain_value_error_local", classified_retryable=False),
    facts("plain_type_error_local", "type", "bad argument", classified_retryable=False),
    # 3. "'NoneType' object is not iterable" TypeErrors are upstream shape mismatches → retry.
    facts(
        "nontype_not_iterable_retryable",
        "type",
        "'NoneType' object is not iterable",
    ),
    # 4-7. Explicit exclusions from the local-bug verdict, all taking the backoff path.
    facts("provider_stream_parse_value_error", "value", "Expected value at line 1 column 2"),
    facts("json_decode_error_not_local", "json", "Expecting value"),
    facts("unicode_encode_error_not_local", "unicode", "x"),
    facts("ssl_error_not_local", "ssl", "bad certificate"),
    # 8. A non-ValueError runtime verdict that is not retryable is still a client error.
    facts("runtime_error_nonretryable_terminal", "other", "boom", classified_retryable=False),
    # 9-11. Retryable / retryable-client reasons stay on the backoff path.
    facts("rate_limit_retryable_fallthrough", "other", "429", classified_reason="rate_limit"),
    facts("format_error_terminal_no_fallback", "other", "400", classified_retryable=False),
    facts(
        "context_overflow_retryable_reason",
        "other",
        "overflow",
        classified_reason="context_overflow",
        classified_retryable=False,
    ),
    # 12. A context-length error vetoes the local-validation client verdict.
    facts("context_length_error_overrides_local", classified_retryable=False, is_context_length_error=True),
    # 13. The image-shrink rung was already spent → client error, fallback gate opens.
    facts(
        "image_shrink_spent_client",
        "other",
        "image too large",
        classified_reason="image_too_large",
        image_shrink_retry_attempted=True,
        compression_attempts=2,
    ),
    # 14-15. The reasoning-disable rung is spent per route visit only.
    facts(
        "reasoning_spent_client_break",
        "other",
        "reasoning mandatory",
        classified_reason="reasoning_mandatory",
        reasoning_mandatory_retry_visit=2,
        route_visit=2,
        has_pending_fallback=True,
        fallback_activation_succeeded=True,
    ),
    facts(
        "reasoning_visit_differs_not_spent",
        "other",
        "reasoning mandatory",
        classified_reason="reasoning_mandatory",
        reasoning_mandatory_retry_visit=1,
        route_visit=2,
    ),
    # 16-17. Client-error branch: unclassified local fallback break, stale-credential continue.
    facts(
        "local_value_error_fallback_break",
        classified_retryable=False,
        has_pending_fallback=True,
        fallback_activation_succeeded=True,
    ),
    facts(
        "client_stale_refresh_continue",
        "other",
        "400",
        classified_reason="format_error",
        classified_retryable=False,
        stale_refresh_succeeded=True,
        retry_count=3,
        compression_attempts=1,
    ),
    # 18-21. Max-retries branch: primary recovery, fallback, then the ladder's three actions.
    facts(
        "exhausted_primary_recovery_continue",
        "other",
        "timeout",
        classified_reason="timeout",
        retry_count=3,
        primary_recovery_succeeded=True,
    ),
    facts(
        "exhausted_fallback_break",
        "other",
        "timeout",
        classified_reason="timeout",
        retry_count=3,
        has_pending_fallback=True,
        fallback_activation_succeeded=True,
    ),
    facts(
        "exhausted_ladder_continue",
        "other",
        "timeout",
        classified_reason="timeout",
        retry_count=3,
        ladder_action="continue",
    ),
    facts(
        "exhausted_ladder_break",
        "other",
        "timeout",
        classified_reason="timeout",
        retry_count=3,
        ladder_action="break",
    ),
    # 22-23. Attended free-tier cooldown bump; attempts_made keeps the original count.
    facts(
        "free_tier_cooldown_bump",
        "other",
        "429",
        classified_reason="rate_limit",
        retry_count=1,
        is_rate_limited=True,
        free_tier_cooldown_ends_turn=True,
    ),
    # 24-25. Backoff branch: abort on interrupt, rebuild on redirect.
    facts(
        "backoff_interrupted_return",
        "other",
        "timeout",
        classified_reason="timeout",
        interrupted=True,
    ),
    facts(
        "backoff_redirect_break",
        "other",
        "timeout",
        classified_reason="timeout",
        redirect_pending=True,
    ),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
