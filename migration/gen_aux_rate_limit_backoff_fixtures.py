"""Record deterministic F4 auxiliary rate-limit backoff decisions from pinned Python.

Source of truth: ``agent/auxiliary_rate_limit_backoff.py``. Every case *executes*
the three real defs on injected facts:

  * ``rate_limit_retry_after`` (:29-36) — provider-declared cooldown from the
    SDK error, with the botocore ``ResponseMetadata.HTTPHeaders`` fallback.
  * ``rate_limit_wait`` (:39-46) — declared cooldown up to 5 s, else the
    jittered 1/2/4 s exponential backoff.
  * ``rate_limit_retry_rungs`` (:49-71) — the one-rung wait/call ladder: the
    yielded ``_LadderStep`` sequence and the ``(response, None)`` /
    ``(None, failure)`` / re-raised-provider-error outcome.

The impure leaves are injected, not performed: ``provider_retry_after_seconds``
and ``parse_retry_after_seconds`` (``agent/retry_utils.py:30-64,185-195``) are
called on in-memory exceptions, so every header/body value is literal and no
HTTP-date clock branch is exercised; the clock/counter-seeded uniform term of
``jittered_backoff`` (``:121-134``) is patched to zero so the recorded wait is
the deterministic schedule base. The ladder driver feeds the real generator a
fake response or raises a pre-classified ``_ClassifiedAttempt``; the ``accept``
and ``same_key_retry`` verdict predicates are injected booleans. There is no
sleep, real client call, logger sink, filesystem read (beyond writing this
fixture), network, credential or LLM call here.

SECURITY: all labels are obvious placeholders; no real error text or secret is
written. Rust replay: ``rust/hermes_core/tests/aux_rate_limit_backoff_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_rate_limit_backoff_fixtures.py
"""

from __future__ import annotations

import json
import random
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_rate_limit_backoff as aux
from agent import auxiliary_error_policy as aux_errors
from agent import retry_utils
from agent.auxiliary_client import _ClassifiedAttempt, _LadderRoute
from agent.error_classifier import FailoverReason

OUT = _REPO / "migration" / "fixtures" / "aux_rate_limit_backoff.json"

# Verbatim constants from agent/auxiliary_rate_limit_backoff.py:20-26.
RATE_LIMIT_RETRIES = 1
RATE_LIMIT_BACKOFF_BASE = 1.0
RATE_LIMIT_BACKOFF_CAP = 4.0
RATE_LIMIT_RETRY_AFTER_CAP = 5.0

# The exact fact key set; the freshness test asserts this allowlist.
FACT_KEYS = (
    "provider_retry_after",
    "botocore_response_dict",
    "botocore_headers_retry_after",
    "attempt",
    "route_task",
    "route_tag",
    "call_succeeded",
    "accepts",
    "same_key_retry",
    "response_label",
    "failure_error_label",
)


class _FakeError(Exception):
    """An exception carrying only the attributes the real helpers read."""

    def __init__(
        self, label: str, *, response: object = None, body: dict | None = None
    ) -> None:
        super().__init__(label)
        self.response = response
        self.body = body


class _BotocoreDict(dict):
    """A botocore response dict that also carries SDK-style ``headers``.

    Real botocore dicts lack that attribute; the extra slot lets one injected
    case pin the helper's documented precedence (SDK header before the dict
    fallback) without changing either real helper.
    """


def _as_float(value: object) -> float | None:
    return None if value is None else float(value)


def _initial_error(
    name: str,
    *,
    headers: dict | None,
    body: dict | None,
    botocore_headers: dict | None,
    response_kind: str,
) -> Exception:
    """Build the first failure's error: SDK-style headers, botocore dict, or none."""
    if response_kind == "absent":
        return Exception(name)
    if response_kind == "botocore":
        response = _BotocoreDict(
            ResponseMetadata={
                "HTTPHeaders": {} if botocore_headers is None else botocore_headers,
            }
        )
        response.headers = headers
        return _FakeError(name, response=response, body=body)
    return _FakeError(name, response=SimpleNamespace(headers=headers), body=body)


def _injected_facts(
    error: Exception,
    *,
    attempt: int,
    route_task: str,
    route_tag: str,
    call_succeeded: bool,
    accepts: bool,
    same_key_retry: bool,
    response_label: str,
    failure_error_label: str,
) -> dict:
    """Record the impure leaves' *results* as literal facts."""
    response = getattr(error, "response", None)
    is_botocore = isinstance(response, dict)
    provider_value = retry_utils.provider_retry_after_seconds(error)
    header_value = (
        retry_utils.parse_retry_after_seconds(
            response.get("ResponseMetadata", {}).get("HTTPHeaders")
        )
        if is_botocore
        else None
    )
    return {
        "provider_retry_after": _as_float(provider_value),
        "botocore_response_dict": is_botocore,
        "botocore_headers_retry_after": _as_float(header_value),
        "attempt": attempt,
        "route_task": route_task,
        "route_tag": route_tag,
        "call_succeeded": call_succeeded,
        "accepts": accepts,
        "same_key_retry": same_key_retry,
        "response_label": response_label,
        "failure_error_label": failure_error_label,
    }


def _step(step: object) -> dict:
    """Project the real ``_LadderStep`` into a serializable replay instruction."""
    if step.kind == "wait":
        return {"kind": "wait", "seconds": float(step.args[0])}
    if step.kind == "call":
        return {"kind": "call"}
    raise AssertionError(f"unexpected ladder step: {step.kind}")


def _verdict(*, reason: str, retryable: bool, quota_exhausted: bool) -> SimpleNamespace:
    """A minimal classified verdict accepted by the real ``same_key_retry``."""
    return SimpleNamespace(
        reason=FailoverReason(reason),
        retryable=retryable,
        error_context={"quota_exhausted": quota_exhausted},
        should_rotate_credential=False,
    )


def _drive_rungs(
    facts: dict, verdict: SimpleNamespace, error: Exception
) -> tuple[list, dict, bool]:
    """Drive the real ``rate_limit_retry_rungs`` through an in-memory ladder driver.

    The initial failure carries the *same* error the top-level wait helpers read,
    so the ladder's own ``rate_limit_wait`` sees the same declared cooldown.
    """
    failure = aux_errors.Failure(
        error=error,
        verdict=verdict,
        rejects_parameter=False,
        client=None,
    )
    route = _LadderRoute(
        client=SimpleNamespace(label="fake-client"),
        task=facts["route_task"],
        tag=facts["route_tag"],
        async_mode=False,
        base_info="",
        resolved_provider="openai",
        resolved_model="model-x",
        resolved_base_url="",
        resolved_api_key=None,
        resolved_api_mode=None,
        final_model="model-x",
        main_runtime=None,
        route_info=None,
        timeout=None,
    )
    kwargs = {"model": "model-x"}

    def accept(_failure: object) -> bool:
        return facts["accepts"]

    ladder = aux.rate_limit_retry_rungs(failure, route, kwargs, accept)

    steps: list[dict] = []
    try:
        step = next(ladder)
        while True:
            steps.append(_step(step))
            if step.kind == "wait":
                step = ladder.send(None)
            elif facts["call_succeeded"]:
                step = ladder.send(SimpleNamespace(label=facts["response_label"]))
            else:
                step = ladder.throw(_ClassifiedAttempt(failure))
    except StopIteration as stop:
        response, last_failure = stop.value
        if response is not None:
            outcome = {"kind": "response", "response": response.label}
            checked = False
        else:
            outcome = {"kind": "failure", "error": str(last_failure.error)}
            # ``same_key_retry`` is only evaluated after a call step; a wait of
            # None breaks before the ladder sends any request.
            checked = bool(steps)
    except Exception as raised:  # health: allow BLE001 -- the ladder re-raises the provider's own error
        outcome = {"kind": "raised", "error": str(raised)}
        checked = False
    return steps, outcome, (checked and aux_errors.same_key_retry(verdict))


def _case(
    name: str,
    *,
    headers: dict | None = None,
    body: dict | None = None,
    botocore_headers: dict | None = None,
    response_kind: str = "headers",
    attempt: int = 1,
    route_task: str = "",
    route_tag: str = "",
    call_succeeded: bool = True,
    accepts: bool = True,
    same_key_retry: bool = True,
    response_label: str = "response-ok",
    failure_error_label: str = "rate-limited",
) -> dict:
    error = _initial_error(
        failure_error_label,
        headers=headers,
        body=body,
        botocore_headers=botocore_headers,
        response_kind=response_kind,
    )
    facts = _injected_facts(
        error,
        attempt=attempt,
        route_task=route_task,
        route_tag=route_tag,
        call_succeeded=call_succeeded,
        accepts=accepts,
        same_key_retry=same_key_retry,
        response_label=response_label,
        failure_error_label=failure_error_label,
    )
    assert tuple(facts) == FACT_KEYS

    verdict = _verdict(
        reason="rate_limit", retryable=True, quota_exhausted=not same_key_retry
    )
    # The uniform jitter is clock/counter seeded; neutralise it so both the
    # top-level wait and the ladder's wait steps are the deterministic base
    # recorded by the Rust port.
    with (
        patch.object(random.Random, "uniform", return_value=0.0),
        patch.object(retry_utils.time, "time_ns", return_value=0),
    ):
        retry_after = _as_float(aux.rate_limit_retry_after(error))
        wait = _as_float(aux.rate_limit_wait(error, attempt))
        steps, outcome, checked_same_key = _drive_rungs(facts, verdict, error)
    expected = {
        "label": f"{route_task or 'call'}{route_tag}",
        "retry_after": retry_after,
        "wait": wait,
        "steps": steps,
        "outcome": outcome,
        "same_key_retry": checked_same_key,
    }
    return {"name": name, "facts": facts, "expected": {"verdict": expected}}


def main() -> None:
    cases = [
        # --- no provider cooldown: jitter-free exponential schedule ----------
        _case("schedule_attempt_1"),
        _case("schedule_attempt_2", attempt=2),
        _case("schedule_attempt_3", attempt=3),
        _case("schedule_attempt_4_capped", attempt=4),
        _case("schedule_no_response_attr", response_kind="absent"),
        # --- SDK Retry-After header (positive) --------------------------------
        _case("header_small", headers={"Retry-After": "2"}),
        _case("header_exact_cap", headers={"Retry-After": 5.0}),
        _case("header_over_cap", headers={"Retry-After": "6"}),
        _case("header_lowercase", headers={"retry-after": "4"}),
        # --- zero / unparseable values fall through to the schedule ----------
        _case("header_zero", headers={"Retry-After": "0"}),
        _case("header_negative", headers={"Retry-After": "-3"}),
        _case("header_unparseable", headers={"Retry-After": "soon"}),
        # --- error body retry_after -------------------------------------------
        _case("body_retry_after", headers=None, body={"retry_after": 3.5}),
        _case("nested_body_retry_after", body={"error": {"retry_after": 2.25}}),
        _case(
            "header_beats_body",
            headers={"Retry-After": "1.5"},
            body={"retry_after": 3.0},
        ),
        # --- botocore response dict fallback ---------------------------------
        _case(
            "botocore_headers",
            response_kind="botocore",
            botocore_headers={"retry-after": "3"},
        ),
        _case(
            "botocore_zero_falls_through",
            response_kind="botocore",
            botocore_headers={"Retry-After": 0},
        ),
        _case(
            "provider_beats_botocore",
            headers={"Retry-After": "2"},
            response_kind="botocore",
            botocore_headers={"Retry-After": "3"},
        ),
        # --- ladder outcomes and label rule ----------------------------------
        _case("call_success", headers={"Retry-After": "1"}, response_label="resp-42"),
        _case(
            "call_failure_same_key",
            headers={"Retry-After": "1"},
            call_succeeded=False,
            same_key_retry=True,
        ),
        _case(
            "call_failure_not_same_key",
            headers={"Retry-After": "1"},
            call_succeeded=False,
            same_key_retry=False,
        ),
        _case(
            "call_failure_rejected",
            headers={"Retry-After": "1"},
            call_succeeded=False,
            accepts=False,
        ),
        _case("cooldown_too_long", headers={"Retry-After": "30"}, call_succeeded=True),
        _case(
            "route_label_task",
            route_task="vision",
            route_tag=":gpt-4o",
            response_label="resp-v",
        ),
        _case("route_label_blank_task", route_task="   ", route_tag="|x"),
    ]
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    assert RATE_LIMIT_RETRIES == 1  # the ported ladder has exactly one rung
    assert RATE_LIMIT_BACKOFF_BASE == 1.0 and RATE_LIMIT_BACKOFF_CAP == 4.0
    assert RATE_LIMIT_RETRY_AFTER_CAP == 5.0
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
