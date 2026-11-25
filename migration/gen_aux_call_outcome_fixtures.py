"""Record deterministic F3 auxiliary call-outcome PURE decisions from pinned Python.

Every case drives the REAL helpers in ``agent/auxiliary_call_outcome.py`` with all
of their dependencies injected. That module has exactly three top-level helpers
(verified by grep): ``embedded_provider_error``, ``is_cancellation`` and
``error_class``. Its impure dependency — ``agent.error_classifier.classify_api_error``
(already ported as ``hermes_providers::classifier``) — is patched with a fake that
returns an injected ``reason.value`` or raises. Nothing here reads config, env,
clock, filesystem, network or credentials.

Pinned Python helpers actually used (no invented API):

* ``agent.auxiliary_call_outcome.embedded_provider_error`` — dict body errors
  verbatim (empty -> ``None``), attribute objects reduced to non-``None``
  ``message`` / ``code`` fields.
* ``agent.auxiliary_call_outcome.is_cancellation`` — ``isinstance`` decisions
  driven by real exception objects.
* ``agent.auxiliary_call_outcome.error_class`` — the classifier reason or
  ``"unknown"``; its classifier is the injected fake.
* ``relay_llm._finish_logical`` — the ``(outcome, error_class)`` composition
  these helpers feed, replayed with the same helpers and the injected fake.

Run with the pinned test python:
    <test python> migration/gen_aux_call_outcome_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_call_outcome as aco
import agent.error_classifier as eclassifier
from agent.error_classifier import ClassifiedError, FailoverReason

OUT = _REPO / "migration" / "fixtures" / "aux_call_outcome.json"

# Freshness fact-shape allowlist. Every recorded case must carry exactly these
# keys — no missing fact and no extra fact. Comparisons use sorted() so any
# set-derived iteration order cannot change the verdict; the emitted JSON keeps
# the pinned Python insertion order (byte-stability with the existing fixture).
FACT_KEYS = (
    "classified_reason",
    "error_is_dict",
    "has_error",
    "is_exception",
    "is_interrupted",
    "logical_model_name_present",
    "outcome",
    "response",
)
EXPECTED_KEYS = (
    "embedded",
    "error_class",
    "final_error_class",
    "final_outcome",
    "is_cancellation",
)

_PROVIDER = "probe-provider"  # injected, never a real credential
_MODEL = "probe-model"


def _check_shape(name: str, record: dict) -> None:
    """Guard the recorded fact/expected shapes against the allowlists."""
    for label, allowlist in (("facts", FACT_KEYS), ("expected", EXPECTED_KEYS)):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


def _jsonable(value: object) -> object:
    """Serialize SDK-style attribute objects (SimpleNamespace) to JSON."""
    if isinstance(value, SimpleNamespace):
        return {key: _jsonable(item) for key, item in vars(value).items()}
    if isinstance(value, dict):
        return {str(key): _jsonable(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(item) for item in value]
    return value


def _fake_classify(reason_value: str | None):
    """Classifier sink: return the injected reason, or raise when it is None."""

    def fake(*args: object, **kwargs: object) -> ClassifiedError:
        if reason_value is None:
            raise RuntimeError("classifier unavailable")  # error_class -> "unknown"
        return ClassifiedError(reason=FailoverReason(reason_value))

    return fake


def _case(
    name: str,
    *,
    response: object,
    error_is_dict: bool = False,
    error: BaseException | None = None,
    classified_reason: str | None = None,
    outcome: str = "failed",
    model_present: bool = True,
) -> dict:
    """Drive the real helpers and record injected facts plus their outcomes."""
    with patch.object(eclassifier, "classify_api_error", _fake_classify(classified_reason)):
        embedded = aco.embedded_provider_error(response)
        if error is None:
            cancelled = None
            eclass = None
        else:
            cancelled = aco.is_cancellation(error)
            eclass = aco.error_class(error, provider=_PROVIDER, model=_MODEL)

        # relay_llm._finish_logical composition, replayed with the same helpers.
        final_outcome = outcome
        final_eclass = None
        if error is not None and model_present:
            if aco.is_cancellation(error):
                final_outcome = "cancelled"
            else:
                final_eclass = aco.error_class(error, provider=_PROVIDER, model=_MODEL)

    facts = {
        "response": _jsonable(response),
        "error_is_dict": error_is_dict,
        "has_error": error is not None,
        "is_exception": isinstance(error, Exception) if error is not None else False,
        "is_interrupted": isinstance(error, InterruptedError) if error is not None else False,
        "classified_reason": classified_reason,
        "logical_model_name_present": model_present,
        "outcome": outcome,
    }
    expected = {
        "embedded": _jsonable(embedded),
        "is_cancellation": cancelled,
        "error_class": eclass,
        "final_outcome": final_outcome,
        "final_error_class": final_eclass,
    }
    record = {"name": name, "facts": facts, "expected": expected}
    _check_shape(name, record)
    return record


def _attr_error(**fields: object) -> SimpleNamespace:
    return SimpleNamespace(**fields)


def _with_provider_error(error: ValueError, embedded: dict) -> ValueError:
    setattr(error, aco.PROVIDER_ERROR_ATTR, embedded)
    return error


def collect() -> list[dict]:
    cases: list[dict] = []

    # 1-12. embedded_provider_error: dict errors vs attribute objects.
    cases.append(_case(
        "embedded_dict_full",
        response={"error": {"message": "upstream error", "code": "E_UP"}},
        error_is_dict=True,
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_dict_with_extra_fields",
        response={"error": {"type": "provider", "message": "m", "code": "c"}},
        error_is_dict=True,
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_dict_empty_is_none",
        response={"error": {}},
        error_is_dict=True,
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_message_and_code",
        response={"error": _attr_error(message="m", code="E")},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_message_only",
        response={"error": _attr_error(message="m")},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_code_only",
        response={"error": _attr_error(code="E")},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_neither_field",
        response={"error": _attr_error(kind="other")},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_null_fields",
        response={"error": _attr_error(message=None, code=None)},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_attr_empty_message_kept",
        response={"error": _attr_error(message="", code=None)},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_missing_error_key",
        response={"choices": []},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_null_error",
        response={"error": None},
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))
    cases.append(_case(
        "embedded_response_not_a_dict",
        response=[{"error": {"message": "ignored"}}],
        error=ValueError("invalid response"),
        classified_reason="incomplete_response",
    ))

    # 13-17. is_cancellation: everything except Exception, plus InterruptedError.
    cases.append(_case(
        "cancel_plain_value_error",
        response={"error": None},
        error=ValueError("boom"),
        classified_reason="rate_limit",
    ))
    cases.append(_case(
        "cancel_interrupted_error",
        response={"error": None},
        error=InterruptedError("stop"),
        classified_reason="rate_limit",
    ))
    cases.append(_case(
        "cancel_keyboard_interrupt",
        response={"error": None},
        error=KeyboardInterrupt(),
        classified_reason="rate_limit",
    ))
    cases.append(_case(
        "cancel_asyncio_cancelled",
        response={"error": None},
        error=asyncio.CancelledError(),
        classified_reason="rate_limit",
    ))
    cases.append(_case(
        "cancel_system_exit",
        response={"error": None},
        error=SystemExit(),
        classified_reason="rate_limit",
    ))

    # 18-21. error_class: injected reason, classifier failure, non-Exception,
    # and a provider_error attribute (reshaped inside the injected classifier).
    cases.append(_case(
        "eclass_auth",
        response={"error": None},
        error=ValueError("401"),
        classified_reason="auth",
    ))
    cases.append(_case(
        "eclass_classifier_raises",
        response={"error": None},
        error=ValueError("unclassifiable"),
        classified_reason=None,
    ))
    cases.append(_case(
        "eclass_non_exception_short_circuits",
        response={"error": None},
        error=KeyboardInterrupt(),
        classified_reason="rate_limit",
    ))
    cases.append(_case(
        "eclass_with_provider_error_attr",
        response={"error": {"message": "up", "code": "E"}},
        error_is_dict=True,
        error=_with_provider_error(ValueError("invalid response"), {"message": "up", "code": "E"}),
        classified_reason="billing",
    ))

    # 22-24. (outcome, error_class) composition in relay_llm._finish_logical.
    cases.append(_case(
        "outcome_success_no_error",
        response={"choices": []},
        error=None,
        outcome="success",
    ))
    cases.append(_case(
        "outcome_failed_without_model_name",
        response={"error": None},
        error=ValueError("boom"),
        classified_reason="rate_limit",
        model_present=False,
    ))
    cases.append(_case(
        "outcome_cancel_without_model_name_keeps_outcome",
        response={"error": None},
        error=InterruptedError("stop"),
        classified_reason="rate_limit",
        model_present=False,
    ))

    return cases


def main() -> None:
    cases = collect()
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(cases), "duplicate case names"
    for case in cases:
        _check_shape(case["name"], case)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
