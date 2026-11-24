"""Record deterministic backend-identity / skip decisions from the pinned Python.

F4 port of the six pure helpers in ``agent/backend_identity.py`` (all real defs,
no invented API):

* ``_norm`` (``:35-36``) — drives the provider/model normalization every identity
  goes through in ``BackendIdentity.build`` (``:50-58``).
* ``_both_first_class`` (``:61-74``) — its registry-membership read is recorded as
  two injected booleans (``PROVIDER_REGISTRY`` is home/plugin scoped).
* ``same_credential_surface`` (``:77-88``).
* ``same_endpoint`` (``:91-96``).
* ``same_deployment`` (``:99-118``) — includes the same-host shim exception
  (``#22548``) and its first-class-provider carve-out (``#70893``).
* ``should_skip_candidate`` (``:127-133``) with the real ``_SCOPE_PREDICATES``
  table (``:121-124``) and its ``same_deployment`` default.

Every case is a closed injected-fact dict built from raw provider/model strings
plus a base URL already normalized by ``hermes_cli.route_identity.normalize_route_base_url``
(``:57``). No real user home, config write, network, clock, LLM call or secret is
read or emitted. The Rust replay is
``rust/hermes_core/tests/backend_identity_parity.rs``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_backend_identity_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.backend_identity as bi  # noqa: E402
from hermes_cli.auth import PROVIDER_REGISTRY  # noqa: E402
from hermes_cli.route_identity import normalize_route_base_url  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "backend_identity.json"

# Real scope wire values (agent/backend_identity.py:23-32).
MODEL = bi.FailureScope.MODEL.value
CREDENTIAL = bi.FailureScope.CREDENTIAL.value
ENDPOINT = bi.FailureScope.ENDPOINT.value
BOGUS = "bogus"  # not an Enum member — exercises the get(..., same_deployment) fallback (:133)

# Real provider ids used below: confirmed members / non-members of PROVIDER_REGISTRY.
_FIRST_CLASS = ("xai-oauth", "xai", "anthropic", "gemini", "deepseek")
_SHIMS = ("custom-shim", "my-proxy")


def _verify_python_contract() -> None:
    """Pin the real helper surface and the registry facts the port relies on."""
    for name in (
        "_norm",
        "_both_first_class",
        "same_credential_surface",
        "same_endpoint",
        "same_deployment",
        "should_skip_candidate",
    ):
        assert callable(getattr(bi, name)), f"missing real helper: {name}"
    assert {s.value for s in bi.FailureScope} == {MODEL, CREDENTIAL, ENDPOINT}
    assert bi._norm("  AbC  ") == "abc"  # :35-36
    assert bi._norm(None) == ""
    assert bi.BackendIdentity().provider == ""  # :46-48 defaults
    assert normalize_route_base_url("HTTPS://API.X.AI:443/v1/") == "https://api.x.ai/v1"
    # Registry membership of the curated names must stay stable across runs.
    for provider in _FIRST_CLASS:
        assert provider in PROVIDER_REGISTRY, f"{provider} left the registry"
    for provider in _SHIMS:
        assert provider not in PROVIDER_REGISTRY, f"{provider} entered the registry"


def _raw(provider: Any = None, model: Any = None, base_url: Any = None) -> dict[str, Any]:
    """A raw ``BackendIdentity.build`` argument bundle."""
    return {"provider": provider, "model": model, "base_url": base_url}


def _case(
    name: str,
    candidate: dict[str, Any],
    failed: dict[str, Any],
    scope: str = MODEL,
) -> dict[str, Any]:
    """Build one case: raw candidate/failed identities + injected facts."""
    built_candidate = bi.BackendIdentity.build(**candidate)
    built_failed = bi.BackendIdentity.build(**failed)
    facts = {
        "candidate": {
            # Raw provider/model are normalized by the Rust `norm` port; base_url is
            # already normalized here (normalize_route_base_url lives in another module).
            "provider": candidate["provider"],
            "model": candidate["model"],
            "base_url": built_candidate.base_url,
        },
        "failed": {
            "provider": failed["provider"],
            "model": failed["model"],
            "base_url": built_failed.base_url,
        },
        "candidate_in_registry": built_candidate.provider in PROVIDER_REGISTRY,
        "failed_in_registry": built_failed.provider in PROVIDER_REGISTRY,
        "scope": scope,
    }
    return {"name": name, "facts": facts}


def _identity(identity: bi.BackendIdentity) -> dict[str, str]:
    return {
        "provider": identity.provider,
        "model": identity.model,
        "base_url": identity.base_url,
    }


def _expected(case: dict[str, Any]) -> dict[str, Any]:
    """Compute expectations from the REAL pinned Python helpers (no reimplementation)."""
    facts = case["facts"]
    built_candidate = bi.BackendIdentity.build(
        provider=facts["candidate"]["provider"],
        model=facts["candidate"]["model"],
        base_url=facts["candidate"]["base_url"],
    )
    built_failed = bi.BackendIdentity.build(
        provider=facts["failed"]["provider"],
        model=facts["failed"]["model"],
        base_url=facts["failed"]["base_url"],
    )
    assert facts["candidate_in_registry"] == (built_candidate.provider in PROVIDER_REGISTRY)
    assert facts["failed_in_registry"] == (built_failed.provider in PROVIDER_REGISTRY)
    scope = facts["scope"]
    real_scope = bi.FailureScope(scope) if scope in {MODEL, CREDENTIAL, ENDPOINT} else MODEL
    return {
        "candidate": _identity(built_candidate),
        "failed": _identity(built_failed),
        "both_first_class": bi._both_first_class(built_candidate, built_failed),
        "same_credential_surface": bi.same_credential_surface(built_candidate, built_failed),
        "same_endpoint": bi.same_endpoint(built_candidate, built_failed),
        "same_deployment": bi.same_deployment(built_candidate, built_failed),
        "skip_model": bi.should_skip_candidate(built_candidate, built_failed, bi.FailureScope.MODEL),
        "skip_credential": bi.should_skip_candidate(
            built_candidate, built_failed, bi.FailureScope.CREDENTIAL
        ),
        "skip_endpoint": bi.should_skip_candidate(
            built_candidate, built_failed, bi.FailureScope.ENDPOINT
        ),
        "skip_scoped": bi.should_skip_candidate(built_candidate, built_failed, real_scope),
    }


def build_cases() -> list[dict[str, Any]]:
    """24 deterministic cases spanning all three axes and every helper branch."""
    shared = "https://shared.infer.dev/v1"
    xai = "https://api.x.ai/v1"
    cases = [
        _case(
            "identical_fully_specified",
            _raw("xai-oauth", "grok-4", xai),
            _raw("xai-oauth", "grok-4", xai),
        ),
        _case(
            "first_class_distinct_providers_shim_url",
            _raw("xai-oauth", "grok-4", shared),
            _raw("anthropic", "grok-4", shared),
        ),
        _case(
            "custom_aliases_same_url_same_model",
            _raw("custom-shim", "grok-4", shared),
            _raw("my-proxy", "grok-4", shared),
        ),
        _case(
            "same_provider_model_two_explicit_urls",
            _raw("xai-oauth", "grok-4", "https://a.x.ai/v1"),
            _raw("xai-oauth", "grok-4", "https://b.x.ai/v1"),
        ),
        _case(
            "same_provider_different_model_same_url",
            _raw("xai-oauth", "grok-4", xai),
            _raw("xai-oauth", "grok-3", xai),
        ),
        _case(
            "same_provider_no_urls_same_model",
            _raw("xai-oauth", "grok-4"),
            _raw("xai-oauth", "grok-4"),
        ),
        _case(
            "same_provider_no_urls_different_model",
            _raw("xai-oauth", "grok-4"),
            _raw("xai-oauth", "grok-3"),
        ),
        _case(
            "distinct_first_class_providers_no_urls",
            _raw("anthropic", "grok-4"),
            _raw("xai-oauth", "grok-4"),
        ),
        _case(
            "unknown_provider_shared_local_url",
            _raw(None, "llama-3", "http://localhost:11434/v1"),
            _raw(None, "llama-3", "http://localhost:11434/v1"),
        ),
        _case(
            "one_provider_missing_shared_url",
            _raw(None, "llama-3", shared),
            _raw("custom-shim", "llama-3", shared),
        ),
        _case(
            "credential_scope_distinct_shims_shared_url",
            _raw("custom-shim", "grok-4", shared),
            _raw("my-proxy", "grok-4", shared),
            CREDENTIAL,
        ),
        _case(
            "endpoint_scope_same_provider_no_url",
            _raw("xai-oauth", "grok-4"),
            _raw("xai-oauth", "grok-3"),
            ENDPOINT,
        ),
        _case(
            "unknown_scope_falls_back_to_deployment",
            _raw("xai-oauth", "grok-4", "https://a.x.ai/v1"),
            _raw("xai-oauth", "grok-4", "https://b.x.ai/v1"),
            BOGUS,
        ),
        _case(
            "normalize_whitespace_case_and_default_port",
            _raw("  XAI-OAUTH  ", "  Grok-4  ", "HTTPS://API.X.AI:443/v1/"),
            _raw("xai-oauth", "grok-4", xai),
        ),
        _case("both_identities_empty", _raw(), _raw()),
        _case(
            "one_sided_base_url_same_provider_model",
            _raw("xai-oauth", "grok-4", xai),
            _raw("xai-oauth", "grok-4"),
        ),
        _case(
            "credential_scope_different_models_same_credential",
            _raw("xai-oauth", "grok-4", xai),
            _raw("xai-oauth", "grok-3", xai),
            CREDENTIAL,
        ),
        _case(
            "first_class_vs_custom_alias_same_url_model",
            _raw("xai-oauth", "grok-4", shared),
            _raw("custom-shim", "grok-4", shared),
        ),
        _case(
            "first_class_distinct_no_urls_different_model",
            _raw("anthropic", "grok-4"),
            _raw("xai-oauth", "grok-3"),
        ),
        _case(
            "same_provider_model_first_class_no_url",
            _raw("gemini", "gemini-2.5"),
            _raw("gemini", "gemini-2.5"),
        ),
        _case(
            "shim_aliases_different_models_same_url",
            _raw("custom-shim", "grok-4", shared),
            _raw("my-proxy", "grok-3", shared),
        ),
        _case(
            "no_provider_no_url_same_model",
            _raw(None, "llama-3"),
            _raw(None, "llama-3"),
        ),
        _case(
            "credential_scope_same_shim_label_same_url",
            _raw("custom-shim", "grok-4", shared),
            _raw("custom-shim", "grok-3", shared),
            CREDENTIAL,
        ),
        _case(
            "endpoint_scope_distinct_shims_shared_url",
            _raw("custom-shim", "grok-4", shared),
            _raw("my-proxy", "grok-3", shared),
            ENDPOINT,
        ),
    ]
    seen = {case["name"] for case in cases}
    assert len(seen) == len(cases), "duplicate case name"
    assert 15 <= len(cases) <= 25, "fixture case count must stay in 15..25"
    return cases


def build_fixture() -> list[dict[str, Any]]:
    _verify_python_contract()
    fixture = []
    for case in build_cases():
        expected = _expected(case)
        fixture.append({"name": case["name"], "facts": case["facts"], "expected": expected})
    return fixture


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixture, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {len(fixture)} backend-identity cases to {OUT}")


if __name__ == "__main__":
    main()
