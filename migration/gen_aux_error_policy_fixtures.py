"""Record deterministic F4 auxiliary error-policy PURE decisions from pinned Python.

Every case drives the REAL helpers in ``agent/auxiliary_error_policy.py`` with
all impure facts injected (a ``ClassifiedError`` verdict built by hand, its
``error_context`` flags, and ``Failure.rejects_parameter``). No HTTP, clock, env,
filesystem, credentials or LLM is read. This fixture is shared by two ports:
``rust/hermes_providers/src/aux_error_policy.rs`` (``AuxErrorFacts``) and the
``hermes_core``-native ``rust/hermes_core/src/aux_error_policy.rs``
(``AuxErrorPolicyFacts``, Python-defaulted ``from_value``).

Pinned Python helpers actually used (no invented API):

* ``agent/auxiliary_error_policy.py::same_provider_retry``,
  ``auth_refresh``, ``same_key_retry``, ``resend_cannot_help``,
  ``benches_provider``, ``fallback_label``, ``ladder_accepts``,
  ``stream_negotiation_reraises`` — the eight pure policy decisions.
* ``agent/error_classifier.py::ClassifiedError``, ``FailoverReason`` and the
  ``TRANSIENT_REASONS`` / ``POLICY_REFUSAL_REASONS`` sets those helpers read.

``classify_attempt`` is deliberately not recorded: it is an impure adapter
(late ``httpx`` import, client attribute reads, ``classify_api_error`` call),
not a pure policy helper.

Run with the pinned test python:
    <test python> migration/gen_aux_error_policy_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
import sys  # noqa: E402

sys.path.insert(0, str(_REPO))

import agent.auxiliary_error_policy as ae  # noqa: E402
from agent.error_classifier import ClassifiedError, FailoverReason as R  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_error_policy.json"

# Freshness fact-shape allowlist. Every recorded case must carry exactly these
# keys — no missing fact and no extra fact. Comparisons use sorted() so any
# set-derived iteration order cannot change the verdict; the emitted JSON keeps
# the pinned Python insertion order (byte-stability with the existing fixture).
FACT_KEYS = (
    "hook_declines_fallback",
    "interrupted",
    "quota_exhausted",
    "reason",
    "rejects_parameter",
    "retryable",
    "route_rejects_model",
    "rung_spent",
    "should_fallback",
    "should_rotate_credential",
    "status_code",
    "statusless_structured",
    "transport_connection",
    "welcome_refusal",
)
EXPECTED_KEYS = (
    "auth_refresh",
    "benches_provider",
    "fallback_label",
    "ladder_accepts",
    "resend_cannot_help",
    "same_key_retry",
    "same_provider_retry",
    "stream_negotiation_reraises",
)


def _check_shape(name: str, record: dict) -> None:
    """Guard the recorded fact/expected shapes against the allowlists."""
    for label, allowlist in (("facts", FACT_KEYS), ("expected", EXPECTED_KEYS)):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


def _case(
    name: str,
    reason: R,
    *,
    rung_spent: bool = False,
    status_code: int | None = None,
    retryable: bool = False,
    should_fallback: bool = False,
    should_rotate_credential: bool = False,
    rejects_parameter: bool = False,
    interrupted: bool = False,
    transport_connection: bool = False,
    statusless_structured: bool = False,
    hook_declines_fallback: bool = False,
    route_rejects_model: bool = False,
    quota_exhausted: bool = False,
    welcome_refusal: bool = False,
) -> dict:
    facts = {
        "reason": reason.value,
        "status_code": status_code,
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
        "welcome_refusal": welcome_refusal,
        "rung_spent": rung_spent,
    }

    context: dict[str, object] = {}
    if interrupted:
        context["interrupted"] = True
    if transport_connection:
        context["transport"] = "connection"
    if statusless_structured:
        context["statusless_structured"] = True
    if hook_declines_fallback:
        context["hook_declines_fallback"] = True
    if route_rejects_model:
        context["route_rejects_model"] = True
    if quota_exhausted:
        context["quota_exhausted"] = True
    if welcome_refusal:
        context["welcome_refusal"] = True

    verdict = ClassifiedError(
        reason=reason,
        status_code=status_code,
        provider="prov",
        model="aux-model",
        message="injected",
        error_context=context,
        retryable=retryable,
        should_rotate_credential=should_rotate_credential,
        should_fallback=should_fallback,
    )
    failure = ae.Failure(Exception("injected"), verdict, rejects_parameter=rejects_parameter)

    expected = {
        "same_provider_retry": ae.same_provider_retry(verdict),
        "auth_refresh": ae.auth_refresh(verdict),
        "same_key_retry": ae.same_key_retry(verdict),
        "resend_cannot_help": ae.resend_cannot_help(verdict),
        "benches_provider": ae.benches_provider(verdict),
        "fallback_label": ae.fallback_label(failure, rung_spent=rung_spent),
        "ladder_accepts": ae.ladder_accepts(failure, rung_spent=rung_spent),
        "stream_negotiation_reraises": ae.stream_negotiation_reraises(verdict),
    }
    record = {"name": name, "facts": facts, "expected": expected}
    _check_shape(name, record)
    return record


def main() -> None:
    cases = [
        _case("timeout_retryable", R.timeout, retryable=True),
        _case("timeout_connection", R.timeout, retryable=True, transport_connection=True),
        _case("overloaded_retryable", R.overloaded, retryable=True),
        _case("server_error_not_retryable", R.server_error, retryable=False),
        _case("auth_rotate", R.auth, should_rotate_credential=True),
        _case("auth_permanent", R.auth_permanent, should_rotate_credential=True),
        _case("billing", R.billing, should_fallback=True),
        _case("quota_exhausted_rate_limit", R.rate_limit, retryable=True, quota_exhausted=True),
        _case("rate_limit_retryable", R.rate_limit, retryable=True),
        _case("upstream_rate_limit", R.upstream_rate_limit, retryable=True),
        _case("interrupted", R.unknown, retryable=False, interrupted=True),
        _case("data_policy_denied", R.data_policy_denied, retryable=True),
        _case("content_policy_blocked_retryable", R.content_policy_blocked, retryable=True,
              should_fallback=True),
        _case("guardrail_blocked", R.guardrail_blocked, retryable=True),
        _case("model_not_found", R.model_not_found, retryable=True),
        _case("model_entitlement", R.model_entitlement, retryable=True),
        _case("parameter_reject_rung_spent", R.format_error, retryable=True, should_fallback=True,
              rejects_parameter=True, rung_spent=True),
        _case("parameter_reject_no_rung", R.format_error, retryable=True, should_fallback=True,
              rejects_parameter=True),
        _case("request_shape_structured", R.format_error, retryable=True,
              statusless_structured=True),
        _case("request_shape_rung_spent", R.format_error, retryable=True, rung_spent=True),
        _case("route_rejects_model", R.unknown, retryable=True, should_fallback=True,
              route_rejects_model=True),
        _case("should_fallback_dynamic_label", R.upstream_blocked, retryable=False,
              should_fallback=True),
        _case("hook_declines_fallback", R.rate_limit, retryable=True, hook_declines_fallback=True),
        _case("ssl_cert_429", R.ssl_cert_verification, status_code=429, retryable=True),
        _case("welcome_refusal", R.unknown, retryable=False, welcome_refusal=True),
    ]
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    assert len({case["name"] for case in cases}) == len(cases), "duplicate case names"
    for case in cases:
        _check_shape(case["name"], case)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False, sort_keys=True) + "\n",
                   encoding="utf-8")


if __name__ == "__main__":
    main()
