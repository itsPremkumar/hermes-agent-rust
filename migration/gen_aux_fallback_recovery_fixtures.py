"""Record deterministic F3 auxiliary fallback-recovery PURE decisions from pinned Python.

Every case drives REAL helpers with all impure facts injected: the physical
``send(client, kwargs)`` result, the classified failure verdict, each rung's
rejection-predicate result, the response value and the "remember rejection"
side effect. No HTTP, clock, env, filesystem, credentials or LLM is read.
This is the fixture source for ``rust/hermes_providers/src/aux_fallback_recovery.rs``.

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_fallback_recovery.py::reapply_repairs`` — the one genuinely
  pure helper in that module; applied to the real strips recorded below.
* ``agent/auxiliary_fallback_recovery.py::send_with_parameter_rungs`` — driven
  with an injected ``send`` callable; its ``(response, failure, repairs)``
  outcomes are the Rust ``AuxRecoveryVerdict`` vocabulary. ``..._async`` is the
  same decision sequence and needs no separate case. ``_parameter_ladder`` is
  exercised through it (route construction + ``max_tokens`` fallback).
* ``agent/auxiliary_client.py::_outcome``, ``_parameter_rungs``,
  ``_ladder_parameter_rungs``, ``_param_rung_accepts``,
  ``_without_temperature``, ``_without_max_tokens``, ``_without_reasoning_fields``.
* ``agent/auxiliary_structured_output.py::_without_structured_output_format``
  and ``agent/auxiliary_reasoning_floor.py::with_reasoning_floor`` — the other
  two strips of ``_parameter_rungs``.
* ``agent/auxiliary_error_policy.py::resend_cannot_help``, ``fallback_label``,
  ``ladder_accepts`` — the classification behind the retry decision.

The error-string -> ``ClassifiedError`` step belongs to
``agent/error_classifier.py`` (already ported as ``hermes_providers::classifier``);
the fixture drives the real classifier on injected error text and records its
verdict fields. The classification group injects those fields directly.

Run with the pinned test python:
    <test python> migration/gen_aux_fallback_recovery_fixtures.py
"""

from __future__ import annotations

import copy
import json
import sys
from contextlib import ExitStack, contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_client as ac  # noqa: E402
import agent.auxiliary_error_policy as ae  # noqa: E402
import agent.auxiliary_fallback_recovery as afr  # noqa: E402
import agent.auxiliary_reasoning_floor as arf  # noqa: E402
import agent.auxiliary_structured_output as aso  # noqa: E402
import hermes_cli.anon_auth as anon  # noqa: E402
from agent.error_classifier import ClassifiedError, FailoverReason  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_fallback_recovery.json"

# `_parameter_rungs` order; each Rust `Repair` name maps to its real strip function.
RUNG_NAMES = (
    "temperature",
    "structured_output_format",
    "reasoning_floor",
    "reasoning_fields",
    "max_tokens",
)
STRIPS = (
    ac._without_temperature,
    aso._without_structured_output_format,
    arf.with_reasoning_floor,
    ac._without_reasoning_fields,
    ac._without_max_tokens,
)
NAME_OF_STRIP = {strip.__name__: name for strip, name in zip(STRIPS, RUNG_NAMES)}

CLIENT = SimpleNamespace(base_url="https://api.example.test/v1", api_key="sk-test")
BASE_KWARGS = {
    "model": "aux-model",
    "messages": [{"role": "user", "content": "hello"}],
    "temperature": 0.7,
    "max_tokens": 64,
}

# Injected provider error text; each triggers exactly one real rung predicate
# (verified against `ac._parameter_rungs` below).
ERRORS = {
    "temperature": "400: Unsupported parameter: 'temperature' is not supported with this model",
    "structured": "400: Extra inputs are not permitted: response_format",
    "reasoning_required": "400: Reasoning is mandatory for this endpoint and cannot be disabled",
    "reasoning_field": "400: Unrecognized request argument supplied: reasoning_effort",
    "max_tokens": "400: unsupported_parameter: max_tokens",
    "policy": "400: Responses cannot be generated due to safety",
}


class ProviderError(RuntimeError):
    """The attribute shape the real rung predicates and classifier read."""

    def __init__(self, message: str, status_code: int = 400):
        super().__init__(message)
        self.status_code = status_code


@contextmanager
def _patches():
    """Replace every impure collaborator the real helpers reach."""
    with ExitStack() as stack:
        for entry in (
            patch.object(anon, "is_anonymous_request", lambda *a, **kw: False),
            patch.object(ac, "_note_relay_auxiliary_error", lambda *a, **kw: None),
            patch.object(ac, "remember_temperature_rejection", lambda *a, **kw: None),
            patch.object(ac, "remember_structured_output_rejection", lambda *a, **kw: None),
            patch.object(ac, "remember_reasoning_floor", lambda *a, **kw: None),
            patch.object(ac.logger, "info"),
            patch.object(ac.logger, "warning"),
        ):
            stack.enter_context(entry)
        yield


def _failure_facts(failure) -> dict:
    verdict = failure.verdict
    context = verdict.error_context
    return {
        "reason": verdict.reason.value,
        "retryable": verdict.retryable,
        "should_fallback": verdict.should_fallback,
        "should_rotate_credential": verdict.should_rotate_credential,
        "rejects_parameter": failure.rejects_parameter,
        "interrupted": bool(context.get("interrupted")),
        "transport_connection": context.get("transport") == "connection",
        "statusless_structured": bool(context.get("statusless_structured")),
        "hook_declines_fallback": bool(context.get("hook_declines_fallback")),
        "route_rejects_model": bool(context.get("route_rejects_model")),
        "quota_exhausted": bool(context.get("quota_exhausted")),
    }


def _classify(error: ProviderError, kwargs: dict) -> dict:
    with _patches():
        failure = ac._classify_failure(error, "prov", CLIENT, kwargs.get("model"), CLIENT.base_url)
    return _failure_facts(failure)


def _rung_matches(error: ProviderError, max_tokens) -> list[bool]:
    """The real `_parameter_rungs` predicates, including the max_tokens gate."""
    with _patches():
        rungs = ac._parameter_rungs(CLIENT, max_tokens)
        return [bool(rung[0](error)) for rung in rungs]


def _replay_case(case: dict) -> dict:
    """Drive the real `send_with_parameter_rungs` with a scripted `send`."""
    kwargs = copy.deepcopy(case["kwargs"])
    replies = []
    for kind, value in case["replies"]:
        if kind == "ok":
            replies.append(("ok", copy.deepcopy(value)))
        else:
            replies.append(("err", ProviderError(ERRORS[value])))
    max_tokens = kwargs.get("max_tokens") or kwargs.get("max_completion_tokens")
    calls: list[dict] = []

    def send(client, sent_kwargs):
        calls.append(copy.deepcopy(sent_kwargs))
        kind, value = replies[len(calls) - 1]
        if kind == "err":
            raise value
        return value

    try:
        with _patches():
            out = afr.send_with_parameter_rungs(
                send, CLIENT, kwargs, task="titling", provider="prov", base_url=CLIENT.base_url
            )
        raised = None
    except Exception as exc:  # health: allow BLE001 -- the ladder re-raises the provider's own error
        out, raised = None, exc

    if raised is not None:
        verdict = "reraised"
        repairs = []
        for before, after in zip(calls, calls[1:]):
            for strip in STRIPS:
                if strip(before) == after:
                    repairs.append(NAME_OF_STRIP[strip.__name__])
                    break
        # The strip of the failing retry was applied to the wire but not committed
        # to `kwargs` in Python (the `rung` re-raised before `kwargs, repairs = ...`).
        committed = repairs[:-1]
        response = None
        failure_reason = _classify(raised, kwargs)["reason"]
    else:
        response, failure, strip_tuple = out
        repairs = [NAME_OF_STRIP[strip.__name__] for strip in strip_tuple]
        committed = repairs
        if failure is None:
            verdict = "first_success" if len(calls) == 1 else "recovered"
            failure_reason = None
        else:
            verdict = "exhausted"
            failure_reason = failure.verdict.reason.value

    sends = []
    for index, sent_kwargs in enumerate(calls):
        kind, value = replies[index]
        if kind == "ok":
            sends.append({"ok": True, "response": value, "failure": None, "rung_matches": []})
        else:
            sends.append(
                {
                    "ok": False,
                    "response": None,
                    "failure": _classify(value, sent_kwargs),
                    "rung_matches": _rung_matches(value, max_tokens),
                }
            )

    with _patches():
        final_kwargs = afr.reapply_repairs(copy.deepcopy(kwargs), [strip for strip in STRIPS if NAME_OF_STRIP[strip.__name__] in committed])

    return {
        "name": case["name"],
        "facts": {"kwargs": kwargs, "sends": sends},
        "expected": {
            "verdict": verdict,
            "response": response,
            "repairs": committed,
            "kwargs": final_kwargs,
            "failure_reason": failure_reason,
            "attempts": len(calls),
        },
    }


def _send_cases() -> list[dict]:
    cases = [
        {"name": "primary_success", "kwargs": BASE_KWARGS, "replies": [("ok", {"id": "resp-1"})]},
        {"name": "temperature_retry_ok", "kwargs": BASE_KWARGS,
         "replies": [("err", "temperature"), ("ok", {"id": "resp-2"})]},
        {"name": "structured_output_retry_ok",
         "kwargs": {**BASE_KWARGS, "response_format": {"type": "json_object"}},
         "replies": [("err", "structured"), ("ok", {"id": "resp-3"})]},
        {"name": "reasoning_floor_retry_ok",
         "kwargs": {**BASE_KWARGS, "reasoning_effort": "none"},
         "replies": [("err", "reasoning_required"), ("ok", {"id": "resp-4"})]},
        {"name": "reasoning_fields_retry_ok",
         "kwargs": {**BASE_KWARGS, "reasoning_effort": "none"},
         "replies": [("err", "reasoning_field"), ("ok", {"id": "resp-5"})]},
        {"name": "max_tokens_retry_ok", "kwargs": BASE_KWARGS,
         "replies": [("err", "max_tokens"), ("ok", {"id": "resp-6"})]},
        {"name": "chained_temperature_then_max_tokens", "kwargs": BASE_KWARGS,
         "replies": [("err", "temperature"), ("err", "max_tokens"), ("ok", {"id": "resp-7"})]},
        {"name": "same_rung_never_retried", "kwargs": BASE_KWARGS,
         "replies": [("err", "temperature"), ("err", "temperature"), ("ok", {"id": "unused"})]},
        {"name": "strip_noop_skips_rung",
         "kwargs": {"model": "aux-model", "messages": [], "max_tokens": 64},
         "replies": [("err", "temperature"), ("ok", {"id": "unused"})]},
        {"name": "policy_refusal_no_retry", "kwargs": BASE_KWARGS,
         "replies": [("err", "policy")]},
        {"name": "unaccepted_retry_reraises", "kwargs": BASE_KWARGS,
         "replies": [("err", "temperature"), ("err", "policy")]},
        {"name": "max_tokens_rung_not_eligible",
         "kwargs": {"model": "aux-model", "messages": []},
         "replies": [("err", "max_tokens")]},
    ]
    return [_replay_case(case) for case in cases]


def _decision(reason, **overrides) -> dict:
    facts = {
        "reason": reason.value,
        "retryable": False,
        "should_fallback": False,
        "should_rotate_credential": False,
        "rejects_parameter": False,
        "interrupted": False,
        "transport_connection": False,
        "statusless_structured": False,
        "hook_declines_fallback": False,
        "route_rejects_model": False,
        "quota_exhausted": False,
    }
    facts.update(overrides)
    return facts


def _classification_cases() -> list[dict]:
    specs = [
        ("content_policy_no_resend", FailoverReason.content_policy_blocked,
         {"retryable": False, "should_fallback": True}),
        ("parameter_rejection_after_rung", FailoverReason.format_error,
         {"retryable": False, "should_fallback": True, "rejects_parameter": True,
          "route_rejects_model": True}),
        ("billing_benches_provider", FailoverReason.billing,
         {"quota_exhausted": True, "should_fallback": True}),
        ("timeout_connection", FailoverReason.timeout,
         {"retryable": True, "transport_connection": True}),
        ("structured_statusless", FailoverReason.unknown,
         {"retryable": True, "should_fallback": True, "statusless_structured": True}),
    ]
    cases = []
    for name, reason, overrides in specs:
        facts = _decision(reason, **overrides)
        failure = _as_failure(facts)
        cases.append({
            "name": name,
            "facts": facts,
            "expected": {
                "resend_cannot_help": ae.resend_cannot_help(failure.verdict),
                "fallback_label": ae.fallback_label(failure, rung_spent=True),
                "ladder_accepts": ae.ladder_accepts(failure, rung_spent=True),
                "param_rung_accepts": ac._param_rung_accepts(failure),
            },
        })
    return cases


def _as_failure(facts: dict):
    """Rebuild an `ae.Failure` from recorded facts (classification group only)."""
    verdict = ClassifiedError(
        reason=FailoverReason(facts["reason"]),
        status_code=400, provider="prov", model="aux-model", message="injected",
        retryable=facts["retryable"], should_compress=False,
        should_rotate_credential=facts["should_rotate_credential"],
        should_fallback=facts["should_fallback"],
        error_context={
            key: True
            for key, value in {
                "interrupted": facts["interrupted"],
                "statusless_structured": facts["statusless_structured"],
                "hook_declines_fallback": facts["hook_declines_fallback"],
                "route_rejects_model": facts["route_rejects_model"],
                "quota_exhausted": facts["quota_exhausted"],
            }.items()
            if value
        } | ({"transport": "connection"} if facts["transport_connection"] else {}),
    )
    return ae.Failure(Exception("injected"), verdict, rejects_parameter=facts["rejects_parameter"])


def _reapply_cases() -> list[dict]:
    specs = [
        ("empty_strip_result_is_falsy", {"max_tokens": 64}, ["max_tokens"]),
        ("three_independent_strips",
         {"temperature": 0.5, "response_format": {"type": "json_object"},
          "reasoning_effort": "none", "model": "m"},
         ["temperature", "structured_output_format", "reasoning_fields"]),
        ("floor_is_a_step_up",
         {"reasoning_effort": "none", "extra_body": {"reasoning": {"enabled": False}}},
         ["reasoning_floor"]),
    ]
    cases = []
    for name, kwargs, names in specs:
        strips = [dict(zip(RUNG_NAMES, STRIPS))[rung] for rung in names]
        with _patches():
            result = afr.reapply_repairs(copy.deepcopy(kwargs), tuple(strips))
        cases.append({
            "name": name,
            "facts": {"kwargs": kwargs, "repairs": names},
            "expected": {"kwargs": result},
        })
    return cases


def _strip_cases() -> list[dict]:
    specs = [
        ("temperature_null_is_present", "temperature", {"temperature": None, "model": "m"}),
        ("structured_only_in_extra_body", "structured_output_format",
         {"extra_body": {"response_format": {"type": "json_object"}}}),
        ("reasoning_keys_in_extra_body", "reasoning_fields",
         {"extra_body": {"reasoning": {"enabled": False}, "temperature": 0.2}}),
        ("floor_disabled_level_value", "reasoning_floor", {"reasoning_effort": "0"}),
    ]
    cases = []
    for name, rung, kwargs in specs:
        strip = dict(zip(RUNG_NAMES, STRIPS))[rung]
        with _patches():
            result = strip(copy.deepcopy(kwargs))
        cases.append({
            "name": name,
            "facts": {"strip": rung, "kwargs": kwargs},
            "expected": {"changed": result is not None, "kwargs": result if result is not None else kwargs},
        })
    return cases


def main() -> None:
    f = {
        "send_decision": _send_cases(),
        "classification": _classification_cases(),
        "reapply_repairs": _reapply_cases(),
        "strips": _strip_cases(),
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
