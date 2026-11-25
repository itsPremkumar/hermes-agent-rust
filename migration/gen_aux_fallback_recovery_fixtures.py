"""Record deterministic F3/F4 auxiliary fallback-recovery decisions from pinned Python.

Source of truth: ``agent/auxiliary_fallback_recovery.py`` (``reapply_repairs``,
``send_with_parameter_rungs``, ``send_with_parameter_rungs_async``,
``_parameter_ladder``) plus the real helpers they call in
``agent/auxiliary_client.py`` (``_without_temperature``, ``_without_max_tokens``,
``_without_reasoning_fields``, ``_param_rung_accepts``),
``agent/auxiliary_structured_output.py`` (``_without_structured_output_format``),
``agent/auxiliary_reasoning_floor.py`` (``with_reasoning_floor``) and
``agent/auxiliary_error_policy.py`` (``resend_cannot_help``, ``fallback_label``,
``ladder_accepts``).

Each *pure* leaf is executed here: all five strips, ``reapply_repairs`` and all
four classification decisions are the real functions on in-memory facts. The
side-effectful ladder drivers (``_drive_ladder`` / ``_drive_ladder_async``,
``send``, ``logger.info``, the ``remember_*`` routes, the error classifier's
HTTP/httpx reads) are NOT run. Their observable outputs are the injected
``rung_matches`` bits and scripted send results; the ladder's decision core is
replayed over those facts exactly as the Rust port does (first matching unsent
rung whose real strip changes the request; accept gate from the real policy
helpers). Every label is an obvious placeholder: no network, clock, sleep,
filesystem read (beyond writing this fixture), env, credential or LLM call.

SECURITY: no real error text or secret is written. Rust replay lives in
``rust/hermes_core/tests/aux_fallback_recovery_parity.rs`` (a second replay of
the same fixture lives in ``rust/hermes_providers``).

Run with the pinned test python:
    <test python> migration/gen_aux_fallback_recovery_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import auxiliary_client as aux_client  # noqa: E402
from agent import auxiliary_error_policy as aux_errors  # noqa: E402
from agent import auxiliary_fallback_recovery as recovery  # noqa: E402
from agent import auxiliary_reasoning_floor as reasoning_floor  # noqa: E402
from agent import auxiliary_structured_output as structured  # noqa: E402
from agent.error_classifier import ClassifiedError, FailoverReason  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_fallback_recovery.json"

# The `_parameter_rungs` order in agent/auxiliary_client.py:7451-7475.
REPAIRS: tuple[tuple[str, object], ...] = (
    ("temperature", aux_client._without_temperature),
    ("structured_output_format", structured._without_structured_output_format),
    ("reasoning_floor", reasoning_floor.with_reasoning_floor),
    ("reasoning_fields", aux_client._without_reasoning_fields),
    ("max_tokens", aux_client._without_max_tokens),
)
REPAIR_NAMES = tuple(name for name, _ in REPAIRS)

# Exact fact-shape allowlists; migration/test_aux_fallback_recovery_parity.py
# asserts the same sets so a drifted fact name is caught on every test run.
FAILURE_KEYS = {
    "reason",
    "retryable",
    "should_fallback",
    "should_rotate_credential",
    "rejects_parameter",
    "interrupted",
    "transport_connection",
    "statusless_structured",
    "hook_declines_fallback",
    "route_rejects_model",
    "quota_exhausted",
}
SEND_KEYS = {"ok", "response", "failure", "rung_matches"}
SEND_FACT_KEYS = {"kwargs", "sends"}
STRIP_FACT_KEYS = {"kwargs", "strip"}
REAPPLY_FACT_KEYS = {"kwargs", "repairs"}


def _failure(
    reason: str,
    *,
    retryable: bool = False,
    should_fallback: bool = True,
    rejects_parameter: bool = False,
    route_rejects_model: bool = False,
    statusless_structured: bool = False,
    hook_declines_fallback: bool = False,
    interrupted: bool = False,
    transport_connection: bool = False,
    quota_exhausted: bool = False,
    should_rotate_credential: bool = False,
) -> dict:
    facts = {
        "reason": reason,
        "retryable": retryable,
        "should_fallback": should_fallback,
        "should_rotate_credential": should_rotate_credential,
        "rejects_parameter": rejects_parameter,
        "interrupted": interrupted,
        "transport_connection": transport_connection,
        "statusless_structured": statusless_structured,
        "hook_declines_fallback": hook_declines_fallback,
        "route_rejects_model": route_rejects_model,
        "quota_exhausted": quota_exhausted,
    }
    assert set(facts) == FAILURE_KEYS
    return facts


def _bits(*indexes: int) -> list[bool]:
    return [index in indexes for index in range(len(REPAIRS))]


def _send(
    ok: bool,
    *,
    response: object = None,
    failure: dict | None = None,
    matches: tuple[int, ...] = (),
) -> dict:
    facts = {
        "ok": ok,
        "response": copy.deepcopy(response),
        "failure": copy.deepcopy(failure),
        # A successful send has no failure to classify, so no rung bits exist.
        "rung_matches": [] if ok else _bits(*matches),
    }
    assert set(facts) == SEND_KEYS
    return facts


def _classified(facts: dict) -> ClassifiedError:
    context = {
        "interrupted": facts["interrupted"],
        "transport": "connection" if facts["transport_connection"] else "http",
        "statusless_structured": facts["statusless_structured"],
        "hook_declines_fallback": facts["hook_declines_fallback"],
        "route_rejects_model": facts["route_rejects_model"],
        "quota_exhausted": facts["quota_exhausted"],
    }
    return ClassifiedError(
        FailoverReason(facts["reason"]),
        retryable=facts["retryable"],
        should_fallback=facts["should_fallback"],
        should_rotate_credential=facts["should_rotate_credential"],
        error_context=context,
    )


def _aux_failure(facts: dict) -> aux_errors.Failure:
    return aux_errors.Failure(
        Exception("injected parameter rejection"),
        _classified(facts),
        facts["rejects_parameter"],
    )


def _classification_case(name: str, facts: dict) -> dict:
    failure = _aux_failure(facts)
    verdict = failure.verdict
    expected = {
        "resend_cannot_help": aux_errors.resend_cannot_help(verdict),
        "fallback_label": aux_errors.fallback_label(failure, rung_spent=True),
        "ladder_accepts": aux_errors.ladder_accepts(failure, rung_spent=True),
        "param_rung_accepts": aux_client._param_rung_accepts(failure),
    }
    return {"name": name, "facts": facts, "expected": expected}


def _strip_case(name: str, facts: dict) -> dict:
    strip = dict(REPAIRS)[facts["strip"]]
    stripped = strip(copy.deepcopy(facts["kwargs"]))
    changed = stripped is not None
    return {
        "name": name,
        "facts": facts,
        "expected": {
            "changed": changed,
            "kwargs": stripped if changed else copy.deepcopy(facts["kwargs"]),
        },
    }


def _reapply_case(name: str, facts: dict) -> dict:
    strips = tuple(dict(REPAIRS)[item] for item in facts["repairs"])
    return {
        "name": name,
        "facts": facts,
        "expected": {"kwargs": recovery.reapply_repairs(copy.deepcopy(facts["kwargs"]), strips)},
    }


def _send_case(name: str, facts: dict) -> dict:
    """Replay the real ladder decision over injected sends, strips and policy gates."""
    kwargs = copy.deepcopy(facts["kwargs"])
    sends = facts["sends"]
    assert set(facts) == SEND_FACT_KEYS

    def result(verdict: str, response: object, final_kwargs: dict, repairs: list[str],
               reason: str | None, attempts: int) -> dict:
        return {
            "name": name,
            "facts": facts,
            "expected": {
                "verdict": verdict,
                "response": copy.deepcopy(response),
                "kwargs": copy.deepcopy(final_kwargs),
                "repairs": repairs,
                "failure_reason": reason,
                "attempts": attempts,
            },
        }

    primary = sends[0]
    if primary["ok"]:
        return result("first_success", primary["response"], kwargs, [], None, 1)

    failure = _aux_failure(primary["failure"])
    repairs: list[str] = []
    available = list(REPAIRS)
    attempts = 1
    while available and not aux_errors.resend_cannot_help(failure.verdict):
        current = sends[attempts - 1] if attempts - 1 < len(sends) else None
        if current is None:
            break
        hit = next(
            (
                rung
                for rung in available
                if current["rung_matches"][REPAIR_NAMES.index(rung[0])]
                and rung[1](kwargs) is not None
            ),
            None,
        )
        if hit is None:
            break
        available.remove(hit)
        retry_kwargs = hit[1](kwargs)
        if attempts >= len(sends):
            break
        attempts += 1
        answer = sends[attempts - 1]
        if answer["ok"]:
            repairs.append(hit[0])
            return result("recovered", answer["response"], retry_kwargs, repairs, None, attempts)
        next_failure = _aux_failure(answer["failure"])
        if not aux_client._param_rung_accepts(next_failure):
            # `_rung` re-raises the provider's own error outside its except.
            reason = next_failure.verdict.reason.value
            return result("reraised", None, kwargs, repairs, reason, attempts)
        kwargs, failure = retry_kwargs, next_failure
        repairs.append(hit[0])

    return result("exhausted", None, kwargs, repairs, failure.verdict.reason.value, attempts)


_BASE_KWARGS = {
    "max_tokens": 64,
    "messages": [{"content": "hello", "role": "user"}],
    "model": "aux-model",
}
_TEMP = {**_BASE_KWARGS, "temperature": 0.7}
_FORMAT = _failure("format_error", rejects_parameter=True)
_FORMAT_ROUTE = _failure("format_error", rejects_parameter=True, route_rejects_model=True)
_REASON = _failure("reasoning_mandatory", retryable=True, should_fallback=False, rejects_parameter=True)
_POLICY = _failure("content_policy_blocked", retryable=False)


def _kwargs(**extra: object) -> dict:
    return copy.deepcopy({**_BASE_KWARGS, **extra})


def _cases() -> dict[str, list[dict]]:
    classification = [
        _classification_case("content_policy_no_resend", _POLICY),
        _classification_case("parameter_rejection_after_rung", _FORMAT_ROUTE),
        _classification_case(
            "billing_benches_provider",
            _failure("billing", quota_exhausted=True),
        ),
        _classification_case(
            "timeout_connection",
            _failure("timeout", retryable=True, should_fallback=False, transport_connection=True),
        ),
        _classification_case(
            "structured_statusless",
            _failure("unknown", retryable=True, statusless_structured=True),
        ),
    ]
    reapply = [
        _reapply_case(
            "empty_strip_result_is_falsy",
            {"kwargs": {"max_tokens": 64}, "repairs": ["max_tokens"]},
        ),
        _reapply_case(
            "three_independent_strips",
            {
                "kwargs": {
                    "model": "m",
                    "reasoning_effort": "none",
                    "response_format": {"type": "json_object"},
                    "temperature": 0.5,
                },
                "repairs": ["temperature", "structured_output_format", "reasoning_fields"],
            },
        ),
        _reapply_case(
            "floor_is_a_step_up",
            {
                "kwargs": {
                    "extra_body": {"reasoning": {"enabled": False}},
                    "reasoning_effort": "none",
                },
                "repairs": ["reasoning_floor"],
            },
        ),
    ]
    send = [
        _send_case(
            "primary_success",
            {"kwargs": copy.deepcopy(_TEMP), "sends": [_send(True, response={"id": "resp-1"})]},
        ),
        _send_case(
            "temperature_retry_ok",
            {
                "kwargs": copy.deepcopy(_TEMP),
                "sends": [
                    _send(False, failure=_FORMAT_ROUTE, matches=(0,)),
                    _send(True, response={"id": "resp-2"}),
                ],
            },
        ),
        _send_case(
            "structured_output_retry_ok",
            {
                "kwargs": _kwargs(response_format={"type": "json_object"}, temperature=0.7),
                "sends": [
                    _send(False, failure=_FORMAT, matches=(1,)),
                    _send(True, response={"id": "resp-3"}),
                ],
            },
        ),
        _send_case(
            "reasoning_floor_retry_ok",
            {
                "kwargs": _kwargs(reasoning_effort="none", temperature=0.7),
                "sends": [
                    _send(False, failure=_REASON, matches=(2,)),
                    _send(True, response={"id": "resp-4"}),
                ],
            },
        ),
        _send_case(
            "reasoning_fields_retry_ok",
            {
                "kwargs": _kwargs(reasoning_effort="none", temperature=0.7),
                "sends": [
                    _send(False, failure=_REASON, matches=(3,)),
                    _send(True, response={"id": "resp-5"}),
                ],
            },
        ),
        _send_case(
            "max_tokens_retry_ok",
            {
                "kwargs": copy.deepcopy(_TEMP),
                "sends": [
                    _send(False, failure=_FORMAT, matches=(4,)),
                    _send(True, response={"id": "resp-6"}),
                ],
            },
        ),
        _send_case(
            "chained_temperature_then_max_tokens",
            {
                "kwargs": copy.deepcopy(_TEMP),
                "sends": [
                    _send(False, failure=_FORMAT_ROUTE, matches=(0,)),
                    _send(False, failure=_FORMAT, matches=(4,)),
                    _send(True, response={"id": "resp-7"}),
                ],
            },
        ),
        _send_case(
            "same_rung_never_retried",
            {
                "kwargs": copy.deepcopy(_TEMP),
                "sends": [
                    _send(False, failure=_FORMAT_ROUTE, matches=(0,)),
                    _send(False, failure=_FORMAT_ROUTE, matches=(0,)),
                ],
            },
        ),
        _send_case(
            "strip_noop_skips_rung",
            {
                "kwargs": {"max_tokens": 64, "messages": [], "model": "aux-model"},
                "sends": [_send(False, failure=_FORMAT_ROUTE, matches=(0,))],
            },
        ),
        _send_case(
            "policy_refusal_no_retry",
            {"kwargs": copy.deepcopy(_TEMP), "sends": [_send(False, failure=_POLICY)]},
        ),
        _send_case(
            "unaccepted_retry_reraises",
            {
                "kwargs": copy.deepcopy(_TEMP),
                "sends": [
                    _send(False, failure=_FORMAT_ROUTE, matches=(0,)),
                    _send(False, failure=_POLICY),
                ],
            },
        ),
        _send_case(
            "max_tokens_rung_not_eligible",
            {
                "kwargs": {"messages": [], "model": "aux-model"},
                "sends": [_send(False, failure=_FORMAT)],
            },
        ),
    ]
    strips = [
        _strip_case(
            "temperature_null_is_present",
            {"kwargs": {"model": "m", "temperature": None}, "strip": "temperature"},
        ),
        _strip_case(
            "structured_only_in_extra_body",
            {
                "kwargs": {"extra_body": {"response_format": {"type": "json_object"}}},
                "strip": "structured_output_format",
            },
        ),
        _strip_case(
            "reasoning_keys_in_extra_body",
            {
                "kwargs": {
                    "extra_body": {"reasoning": {"enabled": False}, "temperature": 0.2}
                },
                "strip": "reasoning_fields",
            },
        ),
        _strip_case(
            "floor_disabled_level_value",
            {"kwargs": {"reasoning_effort": "0"}, "strip": "reasoning_floor"},
        ),
    ]
    cases = {
        "classification": classification,
        "reapply_repairs": reapply,
        "send_decision": send,
        "strips": strips,
    }
    total = sum(len(group) for group in cases.values())
    assert 15 <= total <= 25, f"expected 15-25 cases, got {total}"
    names = [case["name"] for group in cases.values() for case in group]
    assert len(set(names)) == len(names)
    return cases


def main() -> None:
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(_cases(), indent=2, sort_keys=True, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({sum(len(group) for group in _cases().values())} cases)")


if __name__ == "__main__":
    main()
