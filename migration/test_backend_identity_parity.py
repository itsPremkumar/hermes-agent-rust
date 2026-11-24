"""Python-side freshness guard for the native backend-identity fixtures.

Re-runs the REAL pinned helpers in ``agent/backend_identity.py`` over every recorded
injected-fact case and checks each verdict still matches
``migration/fixtures/backend_identity.json``. The Rust replay is
``rust/hermes_core/tests/backend_identity_parity.rs``.

This module imports the generator so a change to its recorded facts or contract
check breaks the guard until the fixture is regenerated. Registry membership is
injected as literal booleans; the chosen first-class/shim provider names are
re-verified against the live ``PROVIDER_REGISTRY`` by the generator's contract check.

Freshness only — no crate build, no config write, no env/network/clock/LLM read and
no filesystem write beyond reading the fixture.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import agent.backend_identity as bi  # noqa: E402

from gen_backend_identity_fixtures import (  # noqa: E402
    BOGUS,
    CREDENTIAL,
    ENDPOINT,
    MODEL,
    _expected,
    _verify_python_contract,
    build_cases,
)

FIXTURE = _HERE / "fixtures" / "backend_identity.json"

# ---- fact-shape allowlist: keep in sync with every fact the generator records ----
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = {
    "candidate", "failed", "candidate_in_registry", "failed_in_registry", "scope",
}
_IDENTITY_KEYS = {"provider", "model", "base_url"}
_EXPECTED_KEYS = {
    "candidate", "failed", "both_first_class", "same_credential_surface",
    "same_endpoint", "same_deployment", "skip_model", "skip_credential",
    "skip_endpoint", "skip_scoped",
}
_SCOPES = {MODEL, CREDENTIAL, ENDPOINT, BOGUS}
_BOOL_KEYS = {
    "candidate_in_registry", "failed_in_registry", "both_first_class",
    "same_credential_surface", "same_endpoint", "same_deployment",
    "skip_model", "skip_credential", "skip_endpoint", "skip_scoped",
}


def _identity_from_fact(raw: dict[str, Any]) -> bi.BackendIdentity:
    """Rebuild the real identity from a recorded fact dict."""
    return bi.BackendIdentity.build(
        provider=raw["provider"], model=raw["model"], base_url=raw["base_url"]
    )


def _recompute(case: dict[str, Any]) -> dict[str, Any]:
    """Independent recompute from the fixture facts via the REAL Python helpers."""
    facts = case["facts"]
    candidate = _identity_from_fact(facts["candidate"])
    failed = _identity_from_fact(facts["failed"])
    scope = facts["scope"]
    real_scope = bi.FailureScope(scope) if scope in {MODEL, CREDENTIAL, ENDPOINT} else MODEL
    return {
        "candidate": {
            "provider": candidate.provider, "model": candidate.model,
            "base_url": candidate.base_url,
        },
        "failed": {
            "provider": failed.provider, "model": failed.model,
            "base_url": failed.base_url,
        },
        "both_first_class": bi._both_first_class(candidate, failed),
        "same_credential_surface": bi.same_credential_surface(candidate, failed),
        "same_endpoint": bi.same_endpoint(candidate, failed),
        "same_deployment": bi.same_deployment(candidate, failed),
        "skip_model": bi.should_skip_candidate(candidate, failed, bi.FailureScope.MODEL),
        "skip_credential": bi.should_skip_candidate(candidate, failed, bi.FailureScope.CREDENTIAL),
        "skip_endpoint": bi.should_skip_candidate(candidate, failed, bi.FailureScope.ENDPOINT),
        "skip_scoped": bi.should_skip_candidate(candidate, failed, real_scope),
    }


def test_backend_identity_fixture_matches_python_source() -> None:
    _verify_python_contract()
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in source]

    for case, src in zip(cases, source):
        name = case["name"]
        assert case["facts"] == src["facts"], f"{name}: facts drifted from generator"
        expected = case["expected"]
        assert expected == _expected(src), f"{name}: expected drifted from generator"
        assert expected == _recompute(case), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no live object or secret value."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        for key in ("candidate", "failed"):
            assert set(facts[key]) == _IDENTITY_KEYS, name
            for field, value in facts[key].items():
                assert value is None or isinstance(value, str), f"{name}: {key}.{field}"
        assert facts["scope"] in _SCOPES, name
        assert isinstance(facts["candidate_in_registry"], bool), name
        assert isinstance(facts["failed_in_registry"], bool), name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        for key in ("candidate", "failed"):
            assert set(expected[key]) == _IDENTITY_KEYS, name
            assert all(isinstance(value, str) for value in expected[key].values()), name
        for key in _BOOL_KEYS & _EXPECTED_KEYS:
            assert isinstance(expected[key], bool), f"{name}: {key}"


def test_real_helper_rules_are_pinned() -> None:
    """The six real helpers keep their documented semantics (no invented API)."""
    # `_norm` (backend_identity.py:35-36) and BackendIdentity.build defaults (:46-48).
    assert bi._norm("  AbC  ") == "abc"
    assert bi._norm(None) == ""
    assert bi.BackendIdentity() == bi.BackendIdentity("", "", "")

    # `_both_first_class` (:61-74): distinct first-class providers, no empty labels.
    xai = bi.BackendIdentity.build("xai-oauth", "grok-4", "https://shared.infer.dev/v1")
    anthropic = bi.BackendIdentity.build("anthropic", "grok-4", "https://shared.infer.dev/v1")
    shim = bi.BackendIdentity.build("custom-shim", "grok-4", "https://shared.infer.dev/v1")
    assert bi._both_first_class(xai, anthropic)
    assert not bi._both_first_class(xai, xai)  # equal provider
    assert not bi._both_first_class(xai, shim)  # shim not in registry

    # `same_credential_surface` / `same_endpoint` (:77-96).
    assert bi.same_credential_surface(xai, xai)
    assert not bi.same_credential_surface(xai, anthropic)
    assert bi.same_credential_surface(
        bi.BackendIdentity.build(None, None, shim.base_url), shim
    )  # a missing label falls back to a shared URL
    assert bi.same_endpoint(xai, anthropic)  # shared explicit URL
    assert bi.same_endpoint(
        bi.BackendIdentity.build("xai-oauth"), bi.BackendIdentity.build("xai-oauth", "other")
    )  # no URLs → shared label

    # `same_deployment` (:99-118): shim aliases merge, first-class pairs do not.
    assert bi.same_deployment(shim, bi.BackendIdentity.build("my-proxy", "grok-4", shim.base_url))
    assert not bi.same_deployment(xai, anthropic)  # both first-class
    assert bi.same_deployment(
        bi.BackendIdentity.build("xai-oauth", "grok-4"),
        bi.BackendIdentity.build("xai-oauth", "grok-4", "https://api.x.ai/v1"),
    )  # only one explicit URL → not a pool

    # `should_skip_candidate` dispatch via the real table (:121-133).
    assert bi.should_skip_candidate(xai, anthropic, bi.FailureScope.CREDENTIAL) is False
    assert bi.should_skip_candidate(xai, anthropic, bi.FailureScope.ENDPOINT) is True
    assert bi.should_skip_candidate(xai, anthropic) is False  # MODEL default
    assert bi._SCOPE_PREDICATES[bi.FailureScope.MODEL] is bi.same_deployment
