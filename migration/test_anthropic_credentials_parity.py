"""Python-side freshness guard for the Anthropic credential-cores Rust replay.

Re-runs the REAL pinned helpers in ``agent/anthropic_credentials.py`` over every
recorded injected-fact case and checks the twelve outputs still match
``migration/fixtures/anthropic_credentials.json``. The Rust replay is
``rust/hermes_providers/tests/anthropic_credentials_parity.rs``.

All impure inputs (clock, credential readers, adopt flag, pool cooldown, host
match, token resolver) are injected by the generator, so this guard reads no
env, config, clock, network, filesystem or real credentials. Every secret-shaped
fixture value is an obvious ``PLACEHOLDER-*`` literal. Freshness only -- no
crate build.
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

from gen_anthropic_credentials_fixtures import (  # noqa: E402
    CASES,
    EXPECTED_KEYS,
    FACT_KEYS,
    OAUTH_ERROR_KEYS,
    OUT,
    TOKEN_STATE_KEYS,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = set(FACT_KEYS)
_EXPECTED_KEYS = set(EXPECTED_KEYS)
_TEXT_FACTS = {
    "kc_attr_hex",
    "kc_attr_text",
    "mirror_account",
    "access_token",
    "refresh_token",
    "fallback_refresh_token",
    "error_body",
    "error_what",
    "env_token",
    "pool_token",
    "token_model",
    "native_base_url",
    "native_resolved_token",
    "cc_resolved_token",
    "cc_access_token",
    "cc_refreshed",
}
_INT_FACTS = {"now_ms", "expires_at_ms", "error_status"}
_BOOL_FACTS = {
    "error_is_oauth",
    "adopt_external_logins",
    "kc_valid",
    "file_valid",
    "creds_has_refresh",
    "token_blocked",
    "native_azure_host",
    "cc_spent",
}
_OBJECT_FACTS = {"mirror_payload", "keychain_existing", "creds_file_existing", "token_result"}
_OPT_OBJECT_FACTS = {"kc_creds", "file_creds"}
_SECRETS = {
    "PLACEHOLDER-ACCESS",
    "PLACEHOLDER-REFRESH",
    "PLACEHOLDER-FALLBACK",
    "PLACEHOLDER-NEW",
    "PLACEHOLDER-ROT",
    "PLACEHOLDER-A",
    "OLD",
}


def _recorded() -> list[dict[str, Any]]:
    return json.loads(OUT.read_text(encoding="utf-8"))


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def test_fixture_matches_python_source_of_truth() -> None:
    _verify_python_contract()
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, src in zip(cases, source):
        name = case["name"]
        assert case["facts"] == src["facts"], f"{name}: facts drifted from generator"
        assert case["expected"] == src["expected"], f"{name}: expected drifted from generator"
        assert case["expected"] == _expected(case["facts"]), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict -- no live objects or secrets."""
    for case in _recorded():
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name

        for key in _TEXT_FACTS:
            assert facts[key] is None or isinstance(facts[key], str), f"{name}: {key}"
        for key in _INT_FACTS:
            assert _is_int(facts[key]), f"{name}: {key}"
        for key in _BOOL_FACTS:
            assert isinstance(facts[key], bool), f"{name}: {key}"
        for key in _OBJECT_FACTS:
            assert isinstance(facts[key], dict), f"{name}: {key}"
        for key in _OPT_OBJECT_FACTS:
            assert facts[key] is None or isinstance(facts[key], dict), f"{name}: {key}"
        assert facts["scopes"] is None or (
            isinstance(facts["scopes"], list)
            and all(isinstance(item, str) for item in facts["scopes"])
        ), name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert isinstance(expected["keychain_attr"], str), name
        assert expected["mirror_argv"] == ["security", "-i"], name
        assert isinstance(expected["mirror_stdin"], str) and expected["mirror_stdin"].endswith("\n"), name
        for key in ("keychain_merge", "creds_file_merge"):
            assert isinstance(expected[key], dict), f"{name}: {key}"
        assert set(expected["token_state"]) == set(TOKEN_STATE_KEYS), name
        assert _is_int(expected["token_state"]["expires_at_ms"]), name
        assert set(expected["oauth_error"]) == set(OAUTH_ERROR_KEYS), name
        for key in ("relogin_required", "terminal"):
            assert isinstance(expected["oauth_error"][key], bool), f"{name}: {key}"
        for key in ("selected_credential", "preferred_token", "available_token", "resolved_cc_token"):
            value = expected[key]
            assert value is None or isinstance(value, (str, dict)), f"{name}: {key}"
            if isinstance(value, str):
                assert value.startswith("PLACEHOLDER") or value.startswith("sk-ant-") or value == "", f"{name}: {key}"
        assert isinstance(expected["fallback_token"], str), name

        # No real key material: any obviously secret-looking literal must be a placeholder.
        for key in (*_TEXT_FACTS, "access_token", "refresh_token"):
            value = facts.get(key)
            if isinstance(value, str) and value and ("sk-ant-" in value or "PLACEHOLDER" in value):
                assert value.startswith("PLACEHOLDER") or value.startswith("sk-ant-oat01-PLACEHOLDER"), f"{name}: {key}"
        assert facts["access_token"] in _SECRETS or facts["access_token"].startswith("PLACEHOLDER"), name


def test_real_helper_rules_are_pinned() -> None:
    """The ported decision cores keep their documented semantics (no invented API)."""
    from types import SimpleNamespace

    import agent.anthropic_credentials as ac

    assert ac._decode_keychain_attr(None) == ""
    assert ac._decode_keychain_attr(ac.re.fullmatch(ac._KEYCHAIN_ATTR, '"abc"')) == "abc"
    argv, line = ac._keychain_mirror_command("acct", {"k": "v"})
    assert argv == ["security", "-i"] and " -X " in line

    assert ac._is_oauth_token("sk-ant-oat01-x") is True
    assert ac._is_oauth_token("sk-ant-api03-x") is False

    err = ac._oauth_http_error(
        SimpleNamespace(code=400, read=lambda: b'{"error":"invalid_grant"}'), what="refresh"
    )
    assert err.relogin_required is True
    assert ac.is_terminal_anthropic_refresh_error(err) is True
